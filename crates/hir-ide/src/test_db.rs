//! Database used for testing `hir`.

use std::{fmt, panic, sync::Mutex};

use base_db::{
    CrateGraphBuilder, CratesMap, FileSourceRootInput, FileText, Nonce, SourceDatabase, SourceRoot,
    SourceRootId, SourceRootInput, all_crates, relevant_crates, set_all_crates_with_durability,
};

use hir_def::{ModuleId, nameres::crate_def_map};
use hir_expand::EditionedFileId;
use rustc_hash::FxHashMap;
use salsa::Durability;
use span::FileId;
use syntax::TextRange;
use test_utils::extract_annotations;
use triomphe::Arc;

#[salsa::db]
pub(crate) struct TestDB {
    storage: salsa::Storage<Self>,
    files: Arc<base_db::Files>,
    crates_map: Arc<CratesMap>,
    events: Arc<Mutex<Option<Vec<salsa::Event>>>>,
    nonce: Nonce,
}

impl TestDB {
    /// A database that holds no inputs at all, which the events of are logged. [`Self::default`]
    /// allocates singleton inputs; a database that a saved one is restored into must not find
    /// them already there.
    fn bare() -> Self {
        let events = <Arc<Mutex<Option<Vec<salsa::Event>>>>>::default();
        let this = Self {
            storage: salsa::Storage::new(Some(Box::new({
                let events = events.clone();
                move |event| {
                    let mut events = events.lock().unwrap();
                    if let Some(events) = &mut *events {
                        events.push(event);
                    }
                }
            }))),
            events,
            files: Default::default(),
            crates_map: Default::default(),
            nonce: Nonce::new(),
        };
        assert!(hir_def::register_cutoffs(&this), "a cutoff names a query that is not there");
        this
    }
}

/// What one database leaves for the next, as the bytes it would be written as.
pub(crate) struct SavedState {
    /// MessagePack, not JSON: what is saved has maps whose keys are not strings.
    salsa: Vec<u8>,
    files: Vec<u8>,
    crates: Vec<u8>,
    /// What the files held when it was saved, which is what is on the disk to be loaded again when it is restored: a saved
    /// database says of a file how long it is and a hash of it, and not what it holds.
    texts: Vec<(base_db::FileId, Arc<str>)>,
}

impl SavedState {
    /// What Salsa held, as the bytes it was saved as.
    pub(crate) fn salsa_bytes(&self) -> &[u8] {
        &self.salsa
    }

    /// What the files held when it was saved.
    pub(crate) fn texts(&self) -> &[(base_db::FileId, Arc<str>)] {
        &self.texts
    }
}

impl TestDB {
    /// Save the database: what Salsa holds, and the handles to inputs kept outside it.
    pub(crate) fn save(&mut self) -> SavedState {
        let files = rmp_serde::to_vec(&self.files.dump()).unwrap();
        let crates = rmp_serde::to_vec(&self.crates_map.dump()).unwrap();
        let salsa = rmp_serde::to_vec(&<dyn salsa::Database>::as_serialize(self)).unwrap();
        let texts = self
            .files
            .dump()
            .texts()
            .map(|(file_id, _)| (file_id, self.files.file_text(file_id).text(self)))
            .collect();
        SavedState { salsa, files, crates, texts }
    }

    /// A new database holding what `saved` was made from, with the files loaded into it as they were when it was saved, as
    /// loading a workspace into a restored database does.
    pub(crate) fn restore(saved: &SavedState) -> Self {
        Self::restore_loading(saved, &saved.texts)
    }

    /// A new database holding what `saved` was made from, with `texts` loaded into it: the files as they are on the disk now.
    pub(crate) fn restore_loading(
        saved: &SavedState,
        texts: &[(base_db::FileId, Arc<str>)],
    ) -> Self {
        let mut db = Self::restore_unloaded(saved);
        let files = db.files.clone();
        for (file_id, text) in texts {
            files.set_file_text_arc(&mut db, *file_id, Arc::clone(text));
        }
        db
    }

    /// A new database holding what `saved` was made from, with the files not loaded: each is known by how long it is and a hash.
    pub(crate) fn restore_unloaded(saved: &SavedState) -> Self {
        let mut db = Self::bare();
        // The types that are restored are built with an interner, which is of the database that is
        // attached: an empty one, that nothing is asked of.
        let scratch = Self::bare();
        crate::attach_db(&scratch, || {
            <dyn salsa::Database>::deserialize(
                &mut db,
                &mut rmp_serde::Deserializer::new(saved.salsa.as_slice()),
            )
            .unwrap();
        });
        db.files.restore(rmp_serde::from_slice(&saved.files).unwrap());
        db.crates_map.restore(rmp_serde::from_slice(&saved.crates).unwrap());
        db
    }
}

impl Default for TestDB {
    fn default() -> Self {
        let mut this = Self::bare();
        hir_def::set_expand_proc_attr_macros(&mut this, true);
        // This needs to be here otherwise `CrateGraphBuilder` panics.
        set_all_crates_with_durability(&mut this, std::iter::empty(), Durability::HIGH);
        _ = base_db::LibraryRoots::builder(Default::default())
            .durability(Durability::MEDIUM)
            .new(&this);
        _ = base_db::LocalRoots::builder(Default::default())
            .durability(Durability::MEDIUM)
            .new(&this);
        CrateGraphBuilder::default().set_in_db(&mut this);
        this
    }
}

impl Clone for TestDB {
    fn clone(&self) -> Self {
        Self {
            storage: self.storage.clone(),
            files: self.files.clone(),
            crates_map: self.crates_map.clone(),
            events: self.events.clone(),
            nonce: self.nonce,
        }
    }
}

impl fmt::Debug for TestDB {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestDB").finish()
    }
}

#[salsa::db]
impl SourceDatabase for TestDB {
    fn file_text(&self, file_id: base_db::FileId) -> FileText {
        self.files.file_text(file_id)
    }

    fn set_file_text(&mut self, file_id: base_db::FileId, text: &str) {
        let files = Arc::clone(&self.files);
        files.set_file_text(self, file_id, text);
    }

    fn set_file_text_arc(&mut self, file_id: base_db::FileId, text: Arc<str>) {
        let files = Arc::clone(&self.files);
        files.set_file_text_arc(self, file_id, text);
    }

    fn set_file_text_with_durability(
        &mut self,
        file_id: base_db::FileId,
        text: &str,
        durability: Durability,
    ) {
        let files = Arc::clone(&self.files);
        files.set_file_text_with_durability(self, file_id, text, durability);
    }

    /// Source root of the file.
    fn source_root(&self, source_root_id: SourceRootId) -> SourceRootInput {
        self.files.source_root(source_root_id)
    }

    fn set_source_root_with_durability(
        &mut self,
        source_root_id: SourceRootId,
        source_root: Arc<SourceRoot>,
        durability: Durability,
    ) {
        let files = Arc::clone(&self.files);
        files.set_source_root_with_durability(self, source_root_id, source_root, durability);
    }

    fn file_source_root(&self, id: base_db::FileId) -> FileSourceRootInput {
        self.files.file_source_root(self, id)
    }

    fn set_file_source_root_with_durability(
        &mut self,
        id: base_db::FileId,
        source_root_id: SourceRootId,
        durability: Durability,
    ) {
        let files = Arc::clone(&self.files);
        files.set_file_source_root_with_durability(self, id, source_root_id, durability);
    }

    fn crates_map(&self) -> Arc<CratesMap> {
        self.crates_map.clone()
    }

    fn nonce_and_revision(&self) -> (Nonce, salsa::Revision) {
        (self.nonce, salsa::plumbing::ZalsaDatabase::zalsa(self).current_revision())
    }

    fn line_column(&self, _file: FileId, _offset: syntax::TextSize) -> Result<(u32, u32), ()> {
        Err(())
    }
}

#[salsa::db]
impl salsa::Database for TestDB {}

impl panic::RefUnwindSafe for TestDB {}

impl TestDB {
    pub(crate) fn module_for_file_opt(&self, file_id: impl Into<FileId>) -> Option<ModuleId> {
        let file_id = file_id.into();
        for &krate in relevant_crates(self, file_id).iter() {
            let crate_def_map = crate_def_map(self, krate);
            for (module_id, data) in crate_def_map.modules() {
                if data.origin.file_id().map(|file_id| file_id.file_id(self)) == Some(file_id) {
                    return Some(module_id);
                }
            }
        }
        None
    }

    pub(crate) fn module_for_file(&self, file_id: impl Into<FileId>) -> ModuleId {
        self.module_for_file_opt(file_id.into()).unwrap()
    }

    pub(crate) fn extract_annotations(
        &self,
    ) -> FxHashMap<EditionedFileId, Vec<(TextRange, String)>> {
        let mut files = Vec::new();
        for &krate in all_crates(self).iter() {
            let crate_def_map = crate_def_map(self, krate);
            for (module_id, _) in crate_def_map.modules() {
                let file_id = crate_def_map[module_id].origin.file_id();
                files.extend(file_id)
            }
        }
        files
            .into_iter()
            .filter_map(|file_id| {
                let text = self.file_text(file_id.file_id(self));
                let annotations = extract_annotations(&text.text(self));
                if annotations.is_empty() {
                    return None;
                }
                Some((file_id, annotations))
            })
            .collect()
    }
}

crate::impl_hir_database!(TestDB);

impl TestDB {
    pub(crate) fn log(&self, f: impl FnOnce()) -> Vec<salsa::Event> {
        *self.events.lock().unwrap() = Some(Vec::new());
        f();
        self.events.lock().unwrap().take().unwrap()
    }

    pub(crate) fn log_executed(&self, f: impl FnOnce()) -> (Vec<String>, Vec<salsa::Event>) {
        let events = self.log(f);
        let executed = events
            .iter()
            .filter_map(|e| match e.kind {
                // This is pretty horrible, but `Debug` is the only way to inspect
                // QueryDescriptor at the moment.
                salsa::EventKind::WillExecute { database_key } => {
                    let ingredient = (self as &dyn salsa::Database)
                        .ingredient_debug_name(database_key.ingredient_index());
                    Some(ingredient.to_string())
                }
                _ => None,
            })
            .collect();
        (executed, events)
    }
}
