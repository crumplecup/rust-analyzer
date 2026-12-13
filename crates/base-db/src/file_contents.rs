//! A file's text, which can leave memory and be read again from the file it came from.
//!
//! A library file (a dependency or the sysroot) never changes during a run, and most of them are read
//! once and not again, so its text need not stay in memory: it is dropped, and read from the disk when
//! something asks for it. A file that has no source (one edited in memory, or made up) is always
//! resident.
//!
//! A text can also be known only by its length and a hash of it, which is how a saved database holds
//! the files it was saved with (see [`FileContents::unloaded`]): the files are read from the disk when
//! the workspace is loaded, and a text that is the one that was saved is taken without anything that
//! read the file being invalidated.

use std::hash::Hasher;
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

use triomphe::Arc;

/// The text of a file, resident or on the disk.
#[derive(Clone)]
pub struct FileContents(Arc<Inner>);

struct Inner {
    /// The text, while it is in memory.
    resident: RwLock<Option<Arc<str>>>,
    /// Where the text can be read from again, once it is known to be on the disk as it is here.
    source: OnceLock<PathBuf>,
    /// How long the text is, to know a file that changed under the run.
    len: usize,
    /// A hash of the text, made when it is first asked for (or given, for a text that is not in memory and was never in
    /// this run).
    hash: OnceLock<u64>,
}

/// A hash of `text` that says the same in every run: what a saved database says of a file, to be compared with what is on the
/// disk when it is restored. A hash that came out otherwise (another release of the standard library) is one that matches
/// nothing, so a file is taken as changed and what read it is run again, which is slow and not wrong.
fn hash_text(text: &str) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    hasher.write(text.as_bytes());
    hasher.finish()
}

impl std::fmt::Debug for FileContents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileContents")
            .field("len", &self.0.len)
            .field("resident", &self.is_resident())
            .finish()
    }
}

impl FileContents {
    /// A text that is in memory, and stays there until it is given a source.
    pub fn resident(text: Arc<str>) -> Self {
        Self(Arc::new(Inner {
            len: text.len(),
            resident: RwLock::new(Some(text)),
            source: OnceLock::new(),
            hash: OnceLock::new(),
        }))
    }

    /// A text that is not in memory and has no source: all that is known of it is how long it is and its `hash` (see
    /// [`FileContents::hash`]), as a saved database says it. It is made resident by [`FileContents::adopt`] with a text that
    /// [`FileContents::matches`], and reading it before that is an error.
    pub fn unloaded(len: usize, hash: u64) -> Self {
        Self(Arc::new(Inner {
            len,
            resident: RwLock::new(None),
            source: OnceLock::new(),
            hash: OnceLock::from(hash),
        }))
    }

    /// A hash of the text, which is the same for the same text in every run. It is made once, from the text.
    pub fn hash(&self) -> u64 {
        *self.0.hash.get_or_init(|| hash_text(&self.get()))
    }

    /// Whether `text` is this text, without reading this one from the disk if it is not in memory.
    pub fn matches(&self, text: &str) -> bool {
        if text.len() != self.0.len {
            return false;
        }
        if let Ok(resident) = self.0.resident.read()
            && let Some(mine) = resident.as_ref()
        {
            return **mine == *text;
        }
        self.hash() == hash_text(text)
    }

    /// Hold `text` in memory, if this text is not in memory and `text` is it (see [`FileContents::matches`]).
    pub fn adopt(&self, text: &Arc<str>) {
        if let Ok(mut resident) = self.0.resident.write()
            && resident.is_none()
            && text.len() == self.0.len
        {
            *resident = Some(Arc::clone(text));
        }
    }

    /// The text, read from the disk if it is not in memory.
    ///
    /// # Panics
    ///
    /// If the text was dropped and the file is not there as it was: a run does not go on with a text
    /// it cannot trust.
    pub fn get(&self) -> Arc<str> {
        if let Ok(resident) = self.0.resident.read()
            && let Some(text) = resident.as_ref()
        {
            return Arc::clone(text);
        }
        let Some(path) = self.0.source.get() else {
            panic!(
                "a file's text was not in memory and has no source to read it from (a file that a saved database held, and \
                 that was not loaded again)"
            );
        };
        let text = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("could not read {} again: {error}", path.display()));
        assert!(
            text.len() == self.0.len,
            "{} changed while the analysis ran: it was {} bytes and is {}",
            path.display(),
            self.0.len,
            text.len()
        );
        let text: Arc<str> = Arc::from(text);
        if let Ok(mut resident) = self.0.resident.write() {
            *resident = Some(Arc::clone(&text));
        }
        text
    }

    /// Whether the text is in memory.
    pub fn is_resident(&self) -> bool {
        self.0.resident.read().is_ok_and(|resident| resident.is_some())
    }

    /// How long the text is.
    pub fn len(&self) -> usize {
        self.0.len
    }

    /// Whether the text is empty.
    pub fn is_empty(&self) -> bool {
        self.0.len == 0
    }

    /// Say where the text can be read from again, and drop it from memory. Its hash is made first if it has none, so that saving
    /// the database does not read the file again. A text that already has a
    /// source keeps that one. Returns how many bytes left memory (none if it was not in memory).
    pub fn make_cold(&self, source: PathBuf) -> usize {
        if self.is_resident() {
            self.hash();
        }
        let _ = self.0.source.set(source);
        self.drop_resident()
    }

    /// Drop the text from memory if it has a source to read it from. Returns how many bytes left.
    pub fn drop_resident(&self) -> usize {
        if self.0.source.get().is_none() {
            return 0;
        }
        match self.0.resident.write() {
            Ok(mut resident) => resident.take().map_or(0, |text| text.len()),
            Err(_) => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    /// A file that is on the disk, and what it holds.
    fn this_file() -> (PathBuf, String) {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/file_contents.rs");
        let text = std::fs::read_to_string(&path).expect("this file");
        (path, text)
    }

    #[test]
    fn a_text_with_no_source_is_not_dropped() {
        let contents = FileContents::resident(Arc::from("fn main() {}"));
        assert_eq!(contents.drop_resident(), 0);
        assert!(contents.is_resident());
        assert_eq!(&*contents.get(), "fn main() {}");
    }

    #[test]
    fn a_cold_text_is_read_again_when_it_is_asked_for_and_stays_in_memory() {
        let (path, text) = this_file();
        let contents = FileContents::resident(Arc::from(text.as_str()));
        assert_eq!(contents.make_cold(path), text.len(), "the bytes that left memory");
        assert!(!contents.is_resident());
        assert_eq!(contents.len(), text.len(), "its length is known without reading it");

        assert_eq!(&*contents.get(), text);
        assert!(contents.is_resident());
        // It can be dropped again, and read again.
        assert_eq!(contents.drop_resident(), text.len());
        assert_eq!(&*contents.get(), text);
    }

    #[test]
    fn what_is_dropped_leaves_memory_once() {
        let (path, text) = this_file();
        let contents = FileContents::resident(Arc::from(text.as_str()));
        assert_eq!(contents.make_cold(path.clone()), text.len());
        assert_eq!(contents.make_cold(path), 0, "nothing was there to drop");
        assert_eq!(contents.drop_resident(), 0);
    }

    #[test]
    fn the_first_source_is_the_one_that_is_kept() {
        let (path, text) = this_file();
        let contents = FileContents::resident(Arc::from(text.as_str()));
        contents.make_cold(path);
        contents.get();
        // Another path is not taken: the text was read from the first, and is the same as it.
        contents.make_cold(PathBuf::from("/does/not/exist.rs"));
        assert_eq!(&*contents.get(), text);
    }

    /// A clone is the same text: what one drops the other does not hold, and what one reads the
    /// other has.
    #[test]
    fn a_clone_shares_what_is_resident() {
        let (path, text) = this_file();
        let contents = FileContents::resident(Arc::from(text.as_str()));
        let clone = contents.clone();
        contents.make_cold(path);
        assert!(!clone.is_resident());
        clone.get();
        assert!(contents.is_resident());
    }

    #[test]
    fn an_unloaded_text_matches_the_text_it_was_made_from_and_no_other() {
        let saved = FileContents::resident(Arc::from("fn main() {}\n"));
        let unloaded = FileContents::unloaded(saved.len(), saved.hash());
        assert!(!unloaded.is_resident());
        assert!(unloaded.matches("fn main() {}\n"));
        assert!(!unloaded.matches("fn main() {} \n"), "the length differs");
        assert!(!unloaded.matches("fn mian() {}\n"), "the same length, another text");
        // Matching does not make it resident: only taking the text does.
        assert!(!unloaded.is_resident());
    }

    #[test]
    fn an_unloaded_text_takes_a_text_that_matches_and_not_one_that_does_not() {
        let text: Arc<str> = Arc::from("fn main() {}\n");
        let unloaded =
            FileContents::unloaded(text.len(), FileContents::resident(text.clone()).hash());
        let longer: Arc<str> = Arc::from("fn main() {}\n\n");
        unloaded.adopt(&longer);
        assert!(!unloaded.is_resident(), "a text of another length is not taken");
        unloaded.adopt(&text);
        assert!(unloaded.is_resident());
        assert_eq!(&*unloaded.get(), "fn main() {}\n");
    }

    #[test]
    fn an_unloaded_text_is_not_read_before_it_is_adopted() {
        let unloaded = FileContents::unloaded(4, 0);
        let message = panic_message(|| drop(unloaded.get()));
        assert!(message.contains("no source to read it from"), "{message}");
    }

    #[test]
    fn a_cold_text_keeps_its_hash_without_reading_the_file_again() {
        let (path, text) = this_file();
        let contents = FileContents::resident(Arc::from(text.as_str()));
        let hash = FileContents::resident(Arc::from(text.as_str())).hash();
        contents.make_cold(path);
        assert!(!contents.is_resident());
        assert_eq!(contents.hash(), hash);
        assert!(!contents.is_resident(), "the hash was made before the text was dropped");
        assert!(contents.matches(&text));
    }

    /// What a function panics with, which is how a run that cannot trust a text ends.
    fn panic_message(f: impl FnOnce()) -> String {
        let error = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
            .expect_err("a run does not go on with a text that it cannot trust");
        match error.downcast::<String>() {
            Ok(message) => *message,
            Err(error) => error.downcast_ref::<&str>().map(|it| it.to_string()).unwrap_or_default(),
        }
    }

    #[test]
    fn a_file_that_changed_under_the_run_is_not_trusted() {
        let (path, _) = this_file();
        let contents = FileContents::resident(Arc::from("not the length of this file"));
        contents.make_cold(path);
        let message = panic_message(|| drop(contents.get()));
        assert!(message.contains("changed while the analysis ran"), "{message}");
    }

    #[test]
    fn a_file_that_is_gone_is_not_trusted() {
        let contents = FileContents::resident(Arc::from("gone"));
        contents.make_cold(PathBuf::from("/does/not/exist.rs"));
        let message = panic_message(|| drop(contents.get()));
        assert!(message.contains("could not read"), "{message}");
    }
}
