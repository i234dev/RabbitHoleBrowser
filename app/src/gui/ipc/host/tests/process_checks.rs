//! Checks of the browser side that need no renderer process: the test drives the
//! other end of the channel. They run on every desktop system.
use super::*;

#[test]
fn a_socket_opens_only_to_a_canonical_address_on_an_open_port() {
    let heads = Arc::new(Mutex::new(Vec::new()));
    let seen = heads.clone();
    let port = serve_conn(move |head, mut stream| {
        lock(&seen).push(path_of(&head));
        let accept = accept_key(&header_of(&head, "sec-websocket-key").unwrap_or_default());
        let _ = stream.write_all(format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n").as_bytes());
    });
    let (cfg, _jar) = cfg_with_jar();
    let own = u(&format!("ws://127.0.0.1:{port}/good"));
    let connect = |change: &dyn Fn(&mut Url)| {
        let (process, end) = rig(&["http://127.0.0.1"], true, &cfg);
        let raw = Raw::new(end);
        let mut url = own.clone();
        change(&mut url);
        raw.send(&ToBrowser::WsConnect { id: 1, url, protocols: Vec::new(), initiator: Initiator::of(&u("http://127.0.0.1/")) });
        let answer = loop {
            match raw.next(Duration::from_secs(20)) {
                Some(ToRenderer::WsOpen { id: 1, result }) => break Some(result.is_ok()),
                Some(_) => {}
                // The browser ended the channel: the message was no message.
                None => break None,
            }
        };
        (answer, process.closing.load(Ordering::SeqCst))
    };
    assert_eq!(connect(&|_| ()).0, Some(true));
    assert_eq!(connect(&|url| url.port = Some(25)).0, Some(false), "a restricted port");
    for bad in ["/a b", "/a\r\nb", "a"] {
        assert_eq!(connect(&|url| url.path = bad.into()), (None, true), "{bad:?}");
    }
    assert_eq!(connect(&|url| url.query = Some("a\r\nb".into())), (None, true));
    assert_eq!(connect(&|url| url.host = "127.0.0.1/a".into()), (None, true));
    assert_eq!(*lock(&heads), ["/good"]);
}

/// What the process of `https://b.test` installs in its window when a
/// document with an opaque origin in the process of `creator` sends it to
/// a blank one.
fn prepares_blank_of(creator: &str) -> bool {
    use crate::gui::browsing_context::BrowsingContexts;
    use rabbithole_engine::script::WindowOpenRequest;
    let (sink, _sent) = sink();
    let registry = BrowsingContexts::new(sink.clone());
    let source = registry.reserve_tab_in(1, 1, Some(creator));
    let host = source.context().host;
    let at = u("https://a.test/page");
    host.document_changed(source.id, at.clone(), "null".into(), Default::default());
    registry.presses(1).grant();
    let window = host.open(WindowOpenRequest {
        source: source.id, source_origin: "null".into(), source_url: at.clone(), source_base_url: at, url: None, name: "w".into(),
        noopener: false, noreferrer: false, activated: false, policy: Default::default(),
    }).unwrap();
    let binding = registry.popup_binding_in(window, 2, 1, Some("https://b.test")).unwrap();
    binding.context().host.document_changed(window, u("https://b.test/"), "https://b.test".into(), Default::default());
    let (tx, rx) = channel();
    registry.attach(window, 2, 1, tx, true);
    binding.ready();
    assert!(host.navigate(source.id, window, u("about:blank"), false));
    let Ok(Inbox::Ui(ToContent::ContextNavigate { ticket, .. })) = rx.try_recv() else { panic!("the navigation") };

    let mut cfg = config(ViewSize::new(320, 240, 1.0));
    let (process, _peer) = rig(&["https://b.test"], true, &cfg);
    cfg.window_context = Some(binding);
    let entry = tab_entry(&cfg, sink, Default::default());
    let call = |call| run_window_call(&process, &process.scope(), &entry, entry.binding.as_ref().unwrap(), entry.host.as_deref().unwrap(), call);
    assert!(matches!(call(RpcCall::Acknowledge { id: window, ticket }), RpcReply::Bool(true)));
    let RpcReply::Bool(prepared) = call(RpcCall::PrepareBlank { id: window, ticket }) else { panic!("no answer") };
    assert_eq!(registry.info(window).unwrap().origin, if prepared { "null" } else { "https://b.test" });
    prepared
}

#[test]
fn a_process_prepares_only_blank_documents_made_by_its_site() {
    assert!(prepares_blank_of("https://b.test"));
    for creator in ["https://a.test", sites::INTERNAL, sites::OPAQUE, sites::FILE] {
        assert!(!prepares_blank_of(creator), "{creator}");
    }
}
