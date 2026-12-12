//! What a live expander does when the proc macro server that it was made for is started again.
//!
//! The servers here are threads that speak the protocol of the real one (the version check, the
//! list of macros, an expansion), so that what is run is the real client, the real expanders that
//! `load_proc_macro` makes, and the real attachment of one to another. What a macro expands to is
//! not what is tested, so a server answers an expansion by saying which server it is.

use std::{
    io::{self, BufRead, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use hir_expand::proc_macro::{
    ProcMacro, ProcMacroExpander, ProcMacroExpansionError, RestoredExpander,
};
use ide_db::{
    RootDatabase,
    base_db::{Env, SourceDatabase},
};
use proc_macro_api::{
    ProtocolFormat,
    client::ProcMacroClient,
    legacy_protocol::msg::{Message, PanicMessage, Request, Response, ServerConfig, SpanMode},
    process::ProcessExit,
    version::CURRENT_API_VERSION,
};
use span::{Edition, EditionedFileId, FileId, Span, SpanAnchor, SyntaxContext};
use tt::{Delimiter, DelimiterKind, TextRange, TopSubtree, TopSubtreeBuilder};
use vfs::AbsPathBuf;

use crate::load_proc_macro;

/// A server that is running, which can be made to die.
struct Server {
    down: Arc<AtomicBool>,
    client: ProcMacroClient,
}

struct NotAProcess;

impl ProcessExit for NotAProcess {
    fn exit_err(&mut self) -> Option<proc_macro_api::client::ServerError> {
        None
    }
}

/// The loop of a server: answers each request, and when it is told that it is down, ends, which the
/// client sees as the server having died.
fn serve(id: u32, down: &AtomicBool, mut input: impl BufRead, mut output: impl Write) {
    let mut buf = String::new();
    while let Ok(Some(request)) = Request::read(&mut input, &mut buf) {
        if down.load(Ordering::SeqCst) {
            return;
        }
        let response = match request {
            Request::ApiVersionCheck {} => Response::ApiVersionCheck(CURRENT_API_VERSION),
            Request::SetConfig(_) => Response::SetConfig(ServerConfig { span_mode: SpanMode::Id }),
            Request::ListMacros { .. } => Response::ListMacros(Ok(vec![(
                "shout".to_owned(),
                proc_macro_api::ProcMacroKind::Bang,
            )])),
            Request::ExpandMacro(_) => {
                Response::ExpandMacro(Err(PanicMessage(format!("answered by server {id}"))))
            }
        };
        if response.write(&mut output).is_err() {
            return;
        }
    }
}

fn start(id: u32) -> Server {
    let down = Arc::new(AtomicBool::new(false));
    let spawned = Arc::clone(&down);
    let spawn = move |_: Option<ProtocolFormat>| {
        let (server_input, client_output) = io::pipe()?;
        let (client_input, server_output) = io::pipe()?;
        let down = Arc::clone(&spawned);
        thread::spawn(move || serve(id, &down, io::BufReader::new(server_input), server_output));
        io::Result::Ok((
            Box::new(NotAProcess) as Box<dyn ProcessExit>,
            Box::new(client_output) as Box<dyn Write + Send + Sync>,
            Box::new(io::BufReader::new(client_input)) as Box<dyn BufRead + Send + Sync>,
        ))
    };
    let path = AbsPathBuf::assert_utf8(std::env::current_exe().expect("this test is a program"));
    let client = ProcMacroClient::with_io_channels(&path, spawn, None, 1)
        .expect("a server that answers the version check");
    Server { down, client }
}

/// The macro of the dylib, as a server hands it out.
fn macro_of(server: &Server) -> ProcMacro {
    // Any file will do as the dylib: what is known of it is when it was modified and how big it is.
    let dylib = AbsPathBuf::assert_utf8(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")))
        .join("Cargo.toml");
    let mut macros =
        load_proc_macro(&server.client, &dylib, &[]).expect("the server lists a macro");
    assert_eq!(macros.len(), 1);
    macros.remove(0)
}

fn expand(expander: &dyn ProcMacroExpander) -> Result<TopSubtree, ProcMacroExpansionError> {
    let db = RootDatabase::new(None);
    let span = Span {
        range: TextRange::empty(0.into()),
        anchor: SpanAnchor {
            file_id: EditionedFileId::new(FileId::from_raw(0), Edition::CURRENT),
            ast_id: span::ROOT_ERASED_FILE_AST_ID,
        },
        ctx: SyntaxContext::root(Edition::CURRENT),
    };
    let input = TopSubtreeBuilder::new(Delimiter {
        open: span,
        close: span,
        kind: DelimiterKind::Invisible,
    })
    .build();
    expander.expand(
        &db as &dyn SourceDatabase,
        &input,
        None,
        &Env::default(),
        span,
        span,
        span,
        String::new(),
    )
}

fn said(result: Result<TopSubtree, ProcMacroExpansionError>) -> String {
    match result {
        Ok(_) => "expanded".to_owned(),
        Err(ProcMacroExpansionError::Panic(it)) => format!("panic: {it}"),
        Err(ProcMacroExpansionError::System(it)) => format!("system: {it}"),
    }
}

#[test]
fn a_server_that_is_started_again_takes_the_place_of_the_one_that_died() {
    let first = start(1);
    let old = macro_of(&first).expander;
    assert_eq!(said(expand(&*old)), "panic: answered by server 1");

    // It dies: what it handed out is no good, and says so.
    first.down.store(true, Ordering::SeqCst);
    assert!(said(expand(&*old)).starts_with("system: "), "{}", said(expand(&*old)));

    // Another one is started, and loads the same dylib: its macro is the same macro.
    let second = start(2);
    let new = macro_of(&second).expander;
    assert!(old.eq_dyn(&*new) && new.eq_dyn(&*old), "the same macro of the same dylib");

    // The old one is given the new one's handle, and is the one that is used from then on.
    assert!(old.attach(&new));
    assert_eq!(said(expand(&*old)), "panic: answered by server 2");
}

#[test]
fn a_macro_is_the_same_as_itself_and_not_as_another() {
    let server = start(1);
    let macro_a = macro_of(&server).expander;
    let macro_b = macro_of(&server).expander;
    assert!(macro_a.eq_dyn(&*macro_b));

    // What was restored from a saved database is the same by its identity, and is not given a
    // server by being attached to one: it is the other way about.
    let identity = macro_a.identity().expect("a live expander has an identity").to_owned();
    let restored: Arc<dyn ProcMacroExpander> = Arc::new(RestoredExpander::new(identity));
    assert!(macro_a.eq_dyn(&*restored));
    assert!(!macro_a.attach(&restored));
    assert!(restored.attach(&macro_a));
}
