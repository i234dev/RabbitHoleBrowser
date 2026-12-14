//! Runtime opt-in only. A fake network broker records every actual request.
//! No external site, process launcher or platform-specific sandbox needed.
use rabbithole_engine::{remote_frame_color, Engine, Page, RemoteAnchor, RemoteFrame, RemoteMessage, Viewport, REMOTE_FRAME_REDIRECT};
use rabbithole_engine::gfx::Canvas;
use rabbithole_engine::net::{
    BrokeredResponse, BrokeredSocket, Destination, FetchError, NetworkBroker, RedirectCheck,
    Request, Response, ResponseType, Url,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const VIEW: Viewport = Viewport { width: 420., height: 260. };
const OWNER: &str = "https://owner.test";
const CHILD: &str = "https://child.test";

#[derive(Default)]
struct Broker { site: String, requests: Mutex<Vec<String>> }

impl NetworkBroker for Broker {
    fn run(&self, req: &Request, _: bool, _: Option<&RedirectCheck>) -> Result<BrokeredResponse, FetchError> {
        // Record document loads, and any unauthorized request even if it is
        // for a subresource. A same-site favicon is routine loader work.
        if matches!(req.dest, Destination::Document | Destination::IFrame | Destination::Frame)
            || req.url.path == "/probe" || rabbithole_engine::net::site_key(&req.url) != self.site {
            self.requests.lock().unwrap().push(req.url.to_string());
        }
        if req.url.path == "/redirect" {
            return Err(FetchError::Other(format!("{REMOTE_FRAME_REDIRECT}{CHILD}/after")));
        }
        let url = if req.url.path == "/foreign-head" { url(CHILD) } else { req.url.clone() };
        Ok(BrokeredResponse {
            url: url.clone(), status: 200, reason: None,
            headers: vec![("content-type".into(), "text/html".into())],
            content_length: None, kind: ResponseType::Basic, url_list: vec![url],
            raw_head: None, abort: None,
            body: Box::new(std::io::Cursor::new(b"<body>local".to_vec())),
        })
    }

    fn read_file(&self, _: &Url) -> Result<Response, FetchError> { panic!("unexpected local file") }
    fn websocket_connect(&self, _: &Url, _: &[String], _: Option<&Url>) -> Result<BrokeredSocket, String> {
        panic!("unexpected socket")
    }
}

fn url(input: &str) -> Url { Url::parse_absolute(input).unwrap() }

fn isolated(site: &str) -> (Engine, Arc<Broker>) {
    let mut engine = Engine::new_bundled_fonts_only();
    let broker = Arc::new(Broker { site: site.into(), ..Default::default() });
    engine.loader.fetcher.network_broker = Some(broker.clone());
    engine.isolate_frames(site.into());
    (engine, broker)
}

fn wait(engine: &Engine, page: &mut Page, ready: impl Fn(&Page) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        engine.tick(page);
        engine.flush_display_list(page);
        if ready(page) { return; }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("timed out waiting for frame transition: {:?}", page.remote_frames());
}

fn first(engine: &Engine, page: &mut Page) -> RemoteFrame {
    wait(engine, page, |p| !p.remote_frames().is_empty());
    page.remote_frames().remove(0)
}

fn check(engine: &Engine, page: &mut Page, js: &str) {
    assert_eq!(engine.eval_in_page(page, js), "true", "{js}");
}

#[test]
fn remote_frames_paint_only_the_marker_and_respect_foreground_and_clipping() {
    let (mut engine, broker) = isolated(OWNER);
    let mut page = engine.load_html(r#"
        <style>*{margin:0;border:0}iframe{display:block;width:220px;height:110px}</style>
        <div style="width:160px;height:100px;overflow:hidden">
          <iframe src="https://child.test/page"></iframe>
        </div>
        <div style="position:absolute;left:0;top:0;width:40px;height:40px;background:#ff0000"></div>
        <iframe style="display:none" src="https://child.test/hidden"></iframe>
    "#, url(OWNER), VIEW);
    wait(&engine, &mut page, |p| p.remote_frames().len() == 2);
    let frames = page.remote_frames();
    let frame = &frames[0];
    assert!(page.frame_pages().is_empty());
    assert!(frame.interactive);
    assert_eq!((frame.rect.w, frame.rect.h), (220., 110.));
    assert_eq!((frame.clip.w, frame.clip.h), (160., 100.));
    assert_eq!(frame.request.dest, Destination::IFrame);
    assert!(frames[1].clip.is_empty() && !frames[1].interactive);
    assert!(broker.requests.lock().unwrap().is_empty());
    let mut canvas = Canvas::new(420, 260);
    engine.render(&page, &mut canvas, 0., 0.);
    let marker = remote_frame_color(frame.id);
    assert_eq!(canvas.data[60 * 420 + 60], marker);
    assert_eq!(canvas.data[20 * 420 + 20], 0xff0000);
    assert_ne!(canvas.data[60 * 420 + 180], marker);
    check(&engine, &mut page, "document.querySelector('iframe').remove();true");
    wait(&engine, &mut page, |p| p.remote_frames().len() == 1);
    let mut removed = Canvas::new(420, 260);
    engine.render(&page, &mut removed, 0., 0.);
    assert!(!removed.data.contains(&marker));
}

#[test]
fn fixed_remote_frames_keep_the_same_descriptor_and_marker_during_scroll() {
    let (mut owner, _) = isolated(OWNER);
    let mut page = owner.load_html(r#"
        <style>
          * { margin:0; border:0 }
          footer { position:fixed; bottom:0; left:12px; height:60px; width:120px; overflow:hidden }
          iframe { display:block; width:160px; height:80px }
        </style>
        <main style="height:5000px"></main>
        <footer><iframe src="https://child.test/foot"></iframe></footer>"#, url(OWNER), VIEW);
    let original = first(&owner, &mut page);
    let marker = remote_frame_color(original.id);
    for scroll in [0., 0.125, 221.8, 3200.125, 24., 0.] {
        owner.set_page_scroll(&mut page, 0., scroll);
        owner.flush_display_list(&mut page);
        let frame = page.remote_frames().remove(0);
        assert!(frame.interactive);
        assert_eq!(frame.anchor, RemoteAnchor::Viewport);
        assert_eq!((frame.id, frame.navigation), (original.id, original.navigation));
        assert_eq!((frame.rect, frame.clip), (original.rect, original.clip));
        assert_eq!((frame.clip.x, frame.clip.y, frame.clip.w, frame.clip.h), (12., 200., 120., 60.));
        let mut canvas = Canvas::new(420, 260);
        owner.render(&page, &mut canvas, 0., scroll);
        assert_eq!(canvas.data[230 * 420 + 80], marker);
        assert_ne!(canvas.data[230 * 420 + 140], marker);
    }
    check(&owner, &mut page, "document.querySelector('footer').style.position='static';true");
    owner.flush_display_list(&mut page);
    let moved = page.remote_frames().remove(0);
    assert_eq!(moved.anchor, RemoteAnchor::Document);
    assert_eq!((moved.id, moved.navigation), (original.id, original.navigation));
}

#[test]
fn fixed_placement_is_relative_to_the_owning_viewport() {
    let (mut owner, _) = isolated(OWNER);
    let mut page = owner.load_html(r#"
        <style>
          * { margin:0; border:0 }
          iframe { display:block; width:130px; height:80px }
          .fixed { position:fixed; left:150px; top:10px }
        </style>
        <iframe srcdoc="<body style='height:700px;margin:0'><iframe style='position:fixed;left:1px;top:3px;width:50px;height:30px;border:0' src='https://child.test/inner'></iframe>"></iframe>
        <iframe class="fixed" srcdoc="<body style='height:700px;margin:0'><iframe style='width:90px;height:80px;border:0' src='https://child.test/outer'></iframe>"></iframe>
        <iframe style="position:fixed;bottom:0;pointer-events:none" src="https://child.test/passive"></iframe>
        <main style="height:5000px"></main>"#, url(OWNER), VIEW);
    wait(&owner, &mut page, |p| p.remote_frames().len() == 3);
    // The local viewports themselves can scroll. A fixed child stays in
    // its local viewport. A normal child moves inside the fixed host.
    assert!(owner.scroll_at(&mut page, 100., 54., 0., 30.));
    assert!(owner.scroll_at(&mut page, 260., 54., 0., 20.));
    for scroll in [0., 118.125, 3200.8] {
        owner.set_page_scroll(&mut page, 0., scroll);
        owner.flush_display_list(&mut page);
        let frames = page.remote_frames();
        let get = |path| frames.iter().find(|f| f.request.url.path == path).unwrap();
        assert_eq!(get("/inner").anchor, RemoteAnchor::Document);
        assert_eq!(get("/outer").anchor, RemoteAnchor::Viewport);
        assert_eq!((get("/inner").rect.y, get("/inner").clip.h), (3., 30.));
        assert_eq!((get("/outer").rect.y, get("/outer").clip.y, get("/outer").clip.h), (-10., 10., 60.));
        let passive = get("/passive");
        assert!(passive.anchor == RemoteAnchor::Viewport && !passive.interactive);
        assert_eq!(passive.rect.y, 180.);
    }
}

#[test]
fn remote_frames_track_sticky_ancestors_and_their_clips_when_scrolling() {
    let (mut owner, _) = isolated(OWNER);
    let mut page = owner.load_html(r#"
        <style>
          * { margin:0; border:0 }
          header { position:sticky; top:8px; height:90px }
          iframe { display:block; width:160px; height:80px }
        </style>
        <div style="height:46px"></div>
        <header><div style="width:120px;height:60px;overflow:hidden">
          <iframe src="https://child.test/sticky"></iframe>
        </div></header>
        <div style="height:1200px"></div>"#, url(OWNER), VIEW);
    let original = first(&owner, &mut page);
    let marker = remote_frame_color(original.id);
    let layer = page.remote_frame_layers().remove(0);
    assert!(matches!(layer.anchor, RemoteAnchor::Sticky(_)));
    for (scroll, y) in [(0., 46.), (118., 8.), (325., 8.), (12., 34.)] {
        owner.set_page_scroll(&mut page, 0., scroll);
        owner.flush_display_list(&mut page);
        let frame = page.remote_frames().remove(0);
        assert_eq!((frame.id, frame.navigation), (original.id, original.navigation));
        assert_eq!(frame.anchor, RemoteAnchor::Document);
        assert_eq!(frame.rect.y - scroll, y);
        assert_eq!((frame.clip.y - scroll, frame.clip.w, frame.clip.h), (y, 120., 60.));
        let current = page.remote_frame_layers().remove(0);
        assert_eq!((layer.rect, layer.clip, layer.anchor), (current.rect, current.clip, current.anchor));
        let (x, y_offset) = layer.anchor.offset((0., scroll));
        assert_eq!(layer.rect.translate(x, y_offset), frame.rect);
        assert_eq!(layer.clip.translate(x, y_offset), frame.clip);
        assert!(frame.interactive);
        let mut canvas = Canvas::new(420, 260);
        owner.render(&page, &mut canvas, 0., scroll);
        let at = (y as usize + 20) * 420;
        assert_eq!(canvas.data[at + 90], marker);
        assert_ne!(canvas.data[at + 140], marker);
        assert_ne!(canvas.data[at + 50 * 420 + 90], marker);
    }
}

#[test]
fn passive_sticky_frame_follows_its_clip_without_becoming_a_target() {
    let (mut owner, _) = isolated(OWNER);
    let mut page = owner.load_html(r#"
        <style>
          * { margin:0; border:0 }
          header { position:sticky; top:8px; height:90px }
          iframe { display:block; width:160px; height:80px; pointer-events:none }
        </style>
        <div style="height:46px"></div>
        <header><div style="width:120px;height:60px;overflow:hidden">
          <iframe src="https://child.test/passive"></iframe>
        </div></header>
        <div style="height:1200px"></div>"#, url(OWNER), VIEW);
    let original = first(&owner, &mut page);
    let marker = remote_frame_color(original.id);
    let mut previous = None;
    for (scroll, y) in [(0., 46.), (118., 8.), (325., 8.), (12., 34.)] {
        owner.set_page_scroll(&mut page, 0., scroll);
        owner.flush_display_list(&mut page);
        let next = page.remote_frame_layers().remove(0);
        assert!(matches!(next.anchor, RemoteAnchor::Sticky(_)) && !next.interactive);
        let geometry = (next.anchor, next.rect, next.clip);
        if let Some(known) = previous { assert_eq!(geometry, known); }
        previous = Some(geometry);
        assert_eq!((next.clip.w, next.clip.h), (120., 60.));
        assert_eq!(next.rect.y + next.anchor.offset((0., scroll)).1 - scroll, y);
        let mut canvas = Canvas::new(420, 260);
        owner.render(&page, &mut canvas, 0., scroll);
        assert_eq!(canvas.data[(y as usize + 20) * 420 + 90], marker);
        assert_ne!(canvas.data[(y as usize + 20) * 420 + 140], marker);
    }
    check(&owner, &mut page, "document.querySelector('iframe').style.pointerEvents='auto';true");
    owner.flush_display_list(&mut page);
    let enabled = page.remote_frame_layers().remove(0);
    assert!(enabled.interactive && matches!(enabled.anchor, RemoteAnchor::Sticky(_)));
    assert_eq!((enabled.id, enabled.navigation), (original.id, original.navigation));
}

#[test]
fn sticky_remote_layer_inherits_the_host_motion_until_the_container_ends() {
    let (mut owner, _) = isolated(OWNER);
    let mut page = owner.load_html(r#"
        <style>
          * { margin:0; border:0 }
          section { height:400px }
          header { position:sticky; top:10%; height:80px }
        </style>
        <section>
          <div style="height:46px"></div>
          <header><iframe style="width:160px;height:80px" srcdoc="<body style='margin:0'><iframe style='display:block;width:120px;height:70px;border:0' src='https://child.test/nested'></iframe>"></iframe></header>
        </section>
        <div style="height:1500px"></div>"#, url(OWNER), VIEW);
    let original = first(&owner, &mut page);
    let layer = page.remote_frame_layers().remove(0);
    assert!(matches!(layer.anchor, RemoteAnchor::Sticky(_)));
    for (scroll, y) in [(0., 46.), (19.5, 26.5), (102.5, 26.), (295., 25.), (560., -240.), (0., 46.)] {
        owner.set_page_scroll(&mut page, 0., scroll);
        owner.flush_display_list(&mut page);
        let current = page.remote_frame_layers().remove(0);
        assert_eq!((layer.rect, layer.clip, layer.anchor), (current.rect, current.clip, current.anchor));
        let (dx, dy) = layer.anchor.offset((0., scroll));
        assert!((layer.rect.y + dy - scroll - y).abs() < 0.001, "at {scroll} got {}", layer.rect.y + dy - scroll);
        assert_eq!(layer.clip.translate(dx, dy), page.remote_frames().remove(0).clip);
    }
    check(&owner, &mut page, "document.querySelector('header').style.position='static';true");
    owner.flush_display_list(&mut page);
    let moved = page.remote_frame_layers().remove(0);
    assert_eq!(moved.anchor, RemoteAnchor::Document);
    assert_eq!((moved.id, moved.navigation), (original.id, original.navigation));
}

#[test]
fn remote_frames_keep_srcdoc_and_same_site_local_but_handoff_foreign_redirects() {
    let (mut engine, broker) = isolated(OWNER);
    let mut page = engine.load_html(r#"
        <iframe src="https://cdn.owner.test/local"></iframe>
        <iframe src="/redirect"></iframe>
        <iframe src="/foreign-head"></iframe>
        <iframe srcdoc="<iframe src='http://owner.test/child'></iframe>"></iframe>
    "#, url(OWNER), VIEW);
    wait(&engine, &mut page, |p| p.remote_frames().len() == 3 && p.frame_pages().len() == 2);
    let frames = page.remote_frames();
    assert_eq!(frames[0].request.url.to_string(), "https://child.test/after");
    assert_eq!(frames[1].request.url.origin(), CHILD);
    assert_eq!(frames[2].ancestors, [OWNER, OWNER]);
    assert_eq!(frames[2].request.url.origin(), "http://owner.test");
    let mut requested = broker.requests.lock().unwrap().clone();
    requested.sort();
    assert_eq!(requested, ["https://cdn.owner.test/local", "https://owner.test/foreign-head", "https://owner.test/redirect"]);
}

#[test]
fn remote_frames_delay_embedded_window_load_until_an_eager_grandchild_finishes() {
    for scripts_disabled in [false, true] {
        let (mut child, _) = isolated(CHILD);
        child.set_remote_parent(vec![OWNER.into()], scripts_disabled, false);
        let mut page = child.load_html(r#"<iframe src="https://nested.test/"></iframe>
            <script>var loads=0;addEventListener('load',()=>loads++)</script>"#, url(CHILD), VIEW);
        let frame = first(&child, &mut page);
        assert!(!page.document_load_complete());
        child.remote_frame_loaded(&mut page, frame.id, frame.navigation);
        wait(&child, &mut page, |p| p.document_load_complete());
        child.remote_document_loaded(&mut page, frame.id, frame.navigation, 1);
        child.tick(&mut page);
        if !scripts_disabled { check(&child, &mut page, "loads===1"); }
    }
}

#[test]
fn remote_frames_preserve_proxy_identity_but_revoke_document_and_old_navigation() {
    let (mut engine, _) = isolated(OWNER);
    let mut page = engine.load_html(r#"<body><script>
        var count=0, frame=document.createElement('iframe');
        document.body.appendChild(frame);
        var proxy=frame.contentWindow;
        frame.onload=()=>count++;
        frame.src='https://child.test/one';
    </script>"#, url(OWNER), VIEW);
    let a = first(&engine, &mut page);
    check(&engine, &mut page, "proxy===frames[0] && frame.contentWindow===proxy && frame.contentDocument===null");
    check(&engine, &mut page, "proxy.location.href='https://child.test/two';true");
    wait(&engine, &mut page, |p| p.remote_frames().iter().any(|f| f.navigation != a.navigation));
    let b = page.remote_frames().remove(0);
    assert_eq!(b.id, a.id);
    assert_eq!(b.request.url.path, "/two");
    let count = engine.eval_in_page(&mut page, "count");
    engine.remote_frame_loaded(&mut page, a.id, a.navigation);
    assert_eq!(engine.eval_in_page(&mut page, "count"), count);
    engine.remote_frame_loaded(&mut page, b.id, b.navigation);
    engine.remote_frame_loaded(&mut page, b.id, b.navigation);
    assert_eq!(engine.eval_in_page(&mut page, "count").parse::<u32>().unwrap(), count.parse::<u32>().unwrap() + 1);
    engine.remote_document_loaded(&mut page, b.id, b.navigation, 1);
    engine.remote_document_loaded(&mut page, b.id, b.navigation, 1);
    engine.remote_document_loaded(&mut page, b.id, b.navigation, 0);
    engine.remote_document_loaded(&mut page, a.id, a.navigation, 2);
    assert_eq!(engine.eval_in_page(&mut page, "count").parse::<u32>().unwrap(), count.parse::<u32>().unwrap() + 2);
    check(&engine, &mut page, "frame.srcdoc='<body>back';true");
    wait(&engine, &mut page, |p| p.remote_frames().is_empty() && !p.frames_loading());
    check(&engine, &mut page, "frame.contentWindow===proxy && frame.contentDocument.body.textContent==='back'");
    let mut canvas = Canvas::new(420, 260);
    engine.render(&page, &mut canvas, 0., 0.);
    assert!(!canvas.data.contains(&remote_frame_color(b.id)));
}

#[test]
fn remote_frames_bridge_only_live_owner_messages_with_bound_source_and_target() {
    let (mut owner, _) = isolated(OWNER);
    let mut parent_page = owner.load_html(r#"
        <iframe src='https://child.test'></iframe>
        <script>var replies=0;addEventListener('message',e=>{
            if(e.origin==='https://child.test' && e.source===frames[0] && e.data.ok===42) replies++;
        });</script>"#, url(OWNER), VIEW);
    let frame = first(&owner, &mut parent_page);
    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(frame.ancestors.clone(), false, false);
    let mut child_page = child.load_html(r#"<script>
        addEventListener('message',e=>{
            if(e.origin==='https://owner.test' && e.source===parent)
                parent.postMessage({ok:e.data+1},'https://owner.test');
        });</script>"#, url(CHILD), VIEW);
    check(&child, &mut child_page, "parent!==window && parent===top && parent.frames[0]===window");
    check(&owner, &mut parent_page, "frames[0].postMessage(41,'https://child.test');true");
    owner.tick(&mut parent_page);
    let mut outgoing = owner.take_remote_messages().remove(0);
    assert_eq!((outgoing.id, outgoing.navigation), (frame.id, frame.navigation));
    outgoing.id = 0;
    outgoing.navigation = 0;
    child.deliver_remote_message(&mut child_page, RemoteMessage {target_origin: "https://wrong.test".into(), ..outgoing.clone()}, OWNER.into());
    child.tick(&mut child_page);
    assert!(child.take_remote_messages().is_empty());
    child.deliver_remote_message(&mut child_page, outgoing, OWNER.into());
    child.tick(&mut child_page);
    let mut reply = child.take_remote_messages().remove(0);
    assert_eq!((reply.id, reply.navigation), (0, 0));
    reply.id = frame.id;
    reply.navigation = frame.navigation;
    owner.deliver_remote_message(&mut parent_page, reply.clone(), CHILD.into());
    owner.deliver_remote_message(&mut parent_page, RemoteMessage { navigation: frame.navigation + 1, ..reply }, CHILD.into());
    check(&owner, &mut parent_page, "replies===1");
}

#[test]
fn remote_frames_check_embedding_policy_and_keep_sandbox_flags_across_navigations() {
    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(vec![OWNER.into()], true, false);
    let mut response = child.loader.load_html("<script>document.title='ran'</script>", url(CHILD), VIEW);
    assert!(child.allows_remote_response(&response));
    response.x_frame_options = Some("DENY".into());
    assert!(!child.allows_remote_response(&response));
    response.csp_headers.push((format!("frame-ancestors {OWNER}"), false));
    assert!(child.allows_remote_response(&response));
    response.csp_headers.push(("frame-ancestors 'none'".into(), false));
    assert!(!child.allows_remote_response(&response));
    response.url = url(OWNER);
    response.csp_headers.clear();
    response.x_frame_options = None;
    assert!(!child.allows_remote_response(&response));
    for _ in 0..2 {
        let mut page = child.load_html("<iframe src='https://nested.test'></iframe><script>document.title='ran'</script>", url(CHILD), VIEW);
        let frame = first(&child, &mut page);
        assert!(frame.scripts_disabled);
        assert_eq!(frame.ancestors, [CHILD, OWNER]);
        let (_, outcome) = child.eval_with_outcome(&mut page, "document.title='ran';location='/blocked'");
        assert!(outcome.navigation.is_none());
        assert_ne!(page.title, "ran");
    }
    child.set_remote_parent(vec![OWNER.into()], false, true);
    response.url = url(CHILD);
    assert!(!child.allows_remote_response(&response));
}

#[test]
fn remote_frames_handoff_named_form_post_and_apply_owner_policy() {
    let (mut owner, broker) = isolated(OWNER);
    let mut page = owner.load_html(r#"<iframe name="dest" sandbox="allow-scripts allow-same-origin allow-forms"></iframe>
        <form target="dest" method="post" action="https://child.test/save"><input name=x value=42></form>"#,
        url(OWNER), VIEW);
    check(&owner, &mut page, "document.querySelector('form').submit();true");
    let frame = first(&owner, &mut page);
    assert_eq!(frame.request.method, "POST");
    assert_eq!(frame.request.dest, Destination::IFrame);
    assert_eq!(frame.request.body.as_ref().unwrap().data, b"x=42");
    assert!(!frame.origin_sandboxed && !frame.scripts_disabled && !frame.forms_disabled);
    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(frame.ancestors, frame.scripts_disabled, frame.origin_sandboxed);
    let mut child_page = child.load_html("<form method=post action='/upload'><input name=y value=7></form>", url(CHILD), VIEW);
    let (_, outcome) = child.eval_with_outcome(&mut child_page, "document.querySelector('form').submit()");
    let submitted = outcome.navigation.unwrap().request;
    assert_eq!(submitted.url.to_string(), "https://child.test/upload");
    assert_eq!(submitted.method, "POST");
    assert_eq!(submitted.body.unwrap().data, b"y=7");

    let mut blocked = owner.load_html(r#"<meta http-equiv="Content-Security-Policy" content="frame-src 'self'">
        <iframe src="https://child.test/secret"></iframe>"#, url(OWNER), VIEW);
    wait(&owner, &mut blocked, |p| !p.frames_loading());
    assert!(blocked.remote_frames().is_empty());
    assert!(broker.requests.lock().unwrap().is_empty());
}

#[test]
fn remote_frames_reject_untrusted_clone_handles_and_wrong_parent_origin() {
    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(vec![OWNER.into()], false, false);
    let mut page = child.load_html("<script>var count=0;addEventListener('message',()=>count++)</script>", url(CHILD), VIEW);
    let message = |data: &str| RemoteMessage {id: 0, navigation: 0, data: data.into(), target_origin: CHILD.into()};
    for packet in [
        r#"{"t":"msg","d":"42","ports":["foreign"]}"#,
        r#"{"t":"msg","d":"{\"t\":\"pl\",\"id\":0}","ports":[]}"#,
        r#"{"t":"msg","d":"{\"t\":\"ta\",\"k\":\"Array\",\"id\":0}","ports":[]}"#,
        r#"{"t":"msg","d":"{\"t\":\"a\",\"id\":0,\"v\":[],\"l\":999}","ports":[]}"#,
    ] {
        child.deliver_remote_message(&mut page, message(packet), OWNER.into());
    }
    let valid = message(r#"{"t":"msg","d":"42","ports":[]}"#);
    child.deliver_remote_message(&mut page, valid.clone(), "https://other.test".into());
    check(&child, &mut page, "count===0");
    child.deliver_remote_message(&mut page, valid, OWNER.into());
    check(&child, &mut page, "count===1");
}

#[test]
fn remote_frames_forbid_sandbox_forms_popups_and_ancestor_navigation() {
    let (mut owner, broker) = isolated(OWNER);
    let mut page = owner.load_html(r#"<iframe name="dest" sandbox="allow-scripts allow-same-origin"></iframe>
        <form target="dest" method="post" action="https://child.test/save"><input name=x value=42></form>"#,
        url(OWNER), VIEW);
    check(&owner, &mut page, "document.querySelector('form').submit();true");
    wait(&owner, &mut page, |p| !p.frames_loading());
    assert!(page.remote_frames().is_empty());
    assert!(broker.requests.lock().unwrap().is_empty());
    check(&owner, &mut page, "document.querySelector('iframe').src='https://child.test';true");
    let frame = first(&owner, &mut page);
    assert!(frame.forms_disabled);
    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(frame.ancestors, false, false);
    child.disable_remote_forms();
    for _ in 0..2 {
        let mut page = child.load_html("<form method=post action='/upload'></form>", url(CHILD), VIEW);
        let (value, outcome) = child.eval_with_outcome(&mut page, r#"
            document.querySelector('form').submit();
            window.open('/popup','_blank');
            window.open('/takeover','_top');
            top.location.href='/change';
            true"#);
        assert_eq!(value, "true");
        assert!(outcome.navigation.is_none() && outcome.new_windows.is_empty());
        let tick = child.tick(&mut page);
        assert!(tick.navigation.is_none() && tick.new_windows.is_empty());
    }
}

#[test]
fn remote_frames_broker_checks_all_ancestor_origins_and_repeated_headers() {
    use rabbithole_engine::allows_embedded_headers;
    let ancestors = [OWNER.into(), "https://outer.test".into()];
    let mut headers = vec![("X-Frame-Options".into(), "DENY".into())];
    let child = url(CHILD);
    assert!(!allows_embedded_headers(&child, &headers, &ancestors));
    headers.push(("Content-Security-Policy-Report-Only".into(), "frame-ancestors *".into()));
    assert!(!allows_embedded_headers(&child, &headers, &ancestors));
    headers.push(("content-security-policy".into(), "frame-ancestors *".into()));
    assert!(allows_embedded_headers(&child, &headers, &ancestors));
    headers.push(("Content-Security-Policy".into(), format!("frame-ancestors {OWNER}")));
    assert!(!allows_embedded_headers(&child, &headers, &ancestors));
    assert!(allows_embedded_headers(&child, &headers, &ancestors[..1]));
    assert!(!allows_embedded_headers(&child, &[], &[]));
}

#[test]
fn remote_frames_validate_bounded_source_lists_for_broker_redirects() {
    use rabbithole_engine::allows_frame_target;
    let policy = ["https://child.test/path/".into(), "https:".into()];
    assert!(allows_frame_target(&policy, OWNER, &url("https://child.test/path/ok"), false));
    assert!(!allows_frame_target(&policy, OWNER, &url(CHILD), false));
    assert!(allows_frame_target(&policy, OWNER, &url(CHILD), true));
    assert!(!allows_frame_target(&policy, OWNER, &url("https://sibling.test"), true));
    assert!(allows_frame_target(&["'self'".into()], OWNER, &url(OWNER), false));
    assert!(!allows_frame_target(&["'self'".into()], OWNER, &url(CHILD), true));
    assert!(!allows_frame_target(&[], "null", &url(CHILD), false));
    assert!(!allows_frame_target(&[], OWNER, &url("data:text/html,test"), false));
    for bad in [vec!["*".into(); 17], vec!["* ".repeat(2049)], vec!["* ;".into()], vec!["".into()]] {
        assert!(!allows_frame_target(&bad, OWNER, &url(CHILD), false));
    }
}

#[test]
fn remote_frames_export_only_enforcing_owner_sources_and_inherit_them_in_srcdoc() {
    let (mut owner, broker) = isolated(OWNER);
    let mut loaded = owner.loader.load_html(r#"
        <base href="https://child.test/">
        <iframe src="page"></iframe>
        <iframe srcdoc="<iframe src='https://other.test/'></iframe><iframe src='https://child.test/nested'></iframe>"></iframe>
        <object data="frame.html" type="text/html"></object>
    "#, url(OWNER), VIEW);
    loaded.csp_headers = vec![
        ("frame-src https://child.test; child-src 'none'; script-src 'nonce-private'; object-src https://child.test/frame.html".into(), false),
        ("child-src https:; default-src * 'nonce-private'".into(), false),
        ("frame-src 'none'; object-src 'none'".into(), true),
    ];
    let mut page = owner.build_page(loaded, VIEW);
    wait(&owner, &mut page, |p| p.remote_frames().len() == 3);
    let frames = page.remote_frames();
    assert_eq!(frames[0].frame_policy, [CHILD, "https:"]);
    assert_eq!(frames[1].request.url.path, "/nested");
    assert_eq!(frames[1].frame_policy, frames[0].frame_policy);
    assert_eq!(frames[2].frame_policy, ["https://child.test/frame.html", "*"]);
    assert!(broker.requests.lock().unwrap().is_empty());
}

#[test]
fn remote_frames_deny_opaque_documents_before_loading_resources_or_scripts() {
    for shared in [false, true] {
        let (mut owner, broker) = isolated(OWNER);
        owner.shared_frame_agents = shared;
        let mut page = owner.load_html(r#"
            <iframe sandbox="allow-scripts" srcdoc="<img src='/probe'><script>parent.postMessage('bad','*')</script>"></iframe>
            <iframe sandbox src="/secret"></iframe>
            <iframe src="data:text/html,<img src='https://child.test/probe'>"></iframe>
            <iframe sandbox="allow-scripts" src="https://child.test/opaque"></iframe>
            <script>var messages=0;addEventListener('message',()=>messages++)</script>"#, url(OWNER), VIEW);
        let descriptor = first(&owner, &mut page);
        assert!(descriptor.origin_sandboxed);
        owner.remote_frame_loaded(&mut page, descriptor.id, descriptor.navigation);
        wait(&owner, &mut page, |p| !p.frames_loading());
        check(&owner, &mut page, "messages===0 && Array.from(document.querySelectorAll('iframe')).every(f=>f.contentDocument===null)");
        assert!(broker.requests.lock().unwrap().is_empty());
    }
}

#[test]
fn remote_frames_renew_identical_src_and_revoke_tightened_sandbox() {
    let (mut owner, _) = isolated(OWNER);
    let mut page = owner.load_html("<iframe src='https://child.test/same'></iframe>", url(OWNER), VIEW);
    let initial = first(&owner, &mut page);
    check(&owner, &mut page, "var f=document.querySelector('iframe');f.src='https://child.test/same';true");
    wait(&owner, &mut page, |p| p.remote_frames().iter().any(|f| f.navigation != initial.navigation));
    let fresh = page.remote_frames().remove(0);
    assert_eq!(initial.id, fresh.id);
    assert_eq!(initial.request.url, fresh.request.url);
    check(&owner, &mut page, "f.setAttribute('sandbox','allow-same-origin');true");
    wait(&owner, &mut page, |p| p.remote_frames().is_empty() && !p.frames_loading());
    check(&owner, &mut page, "f.src='https://child.test/new';true");
    let restricted = first(&owner, &mut page);
    assert!(restricted.scripts_disabled && restricted.forms_disabled && !restricted.origin_sandboxed);
    check(&owner, &mut page, "f.removeAttribute('sandbox');true");
    assert!(first(&owner, &mut page).scripts_disabled);
}

#[test]
fn remote_frames_discard_overtaken_redirect_and_block_csp_denied_destination() {
    let (mut owner, broker) = isolated(OWNER);
    let mut page = owner.load_html("<iframe src='/redirect'></iframe>", url(OWNER), VIEW);
    check(&owner, &mut page, "var f=document.querySelector('iframe');f.srcdoc='<body>replacement';true");
    wait(&owner, &mut page, |p| !p.frames_loading());
    assert!(page.remote_frames().is_empty());
    check(&owner, &mut page, "f.contentDocument.body.textContent==='replacement'");
    let mut page = owner.load_html(r#"<meta http-equiv="Content-Security-Policy" content="frame-src 'self'">
        <iframe src="/redirect"></iframe>"#, url(OWNER), VIEW);
    wait(&owner, &mut page, |p| !p.frames_loading());
    assert!(page.remote_frames().is_empty());
    let requests = broker.requests.lock().unwrap();
    assert!(!requests.is_empty() && requests.iter().all(|url| url == "https://owner.test/redirect"));
}

#[test]
fn remote_frames_keep_invisible_contexts_alive_without_input() {
    let (mut owner, _) = isolated(OWNER);
    let mut page = owner.load_html(r#"
        <div style="opacity:0"><iframe src="https://child.test/transparent"></iframe></div>
        <iframe style="visibility:hidden" src="https://child.test/hidden"></iframe>
        <iframe style="pointer-events:none" src="https://child.test/passive"></iframe>
    "#, url(OWNER), VIEW);
    wait(&owner, &mut page, |p| p.remote_frames().len() == 3);
    let frames = page.remote_frames();
    assert!(frames.iter().all(|f| !f.interactive));
    assert!(frames[0].clip.is_empty() && frames[1].clip.is_empty());
}

#[test]
fn remote_frames_handoff_object_redirect_and_revoke_on_denied_replacement() {
    let (mut owner, broker) = isolated(OWNER);
    let mut page = owner.load_html(r#"
        <meta http-equiv="Content-Security-Policy" content="frame-src 'none'; object-src https://owner.test/redirect https://child.test">
        <object type="text/html" data="/redirect"></object>"#, url(OWNER), VIEW);
    let frame = first(&owner, &mut page);
    assert_eq!(frame.request.dest, Destination::IFrame);
    assert_eq!(frame.request.url.origin(), CHILD);
    assert_eq!(frame.frame_policy, ["https://owner.test/redirect https://child.test"]);
    check(&owner, &mut page, "document.querySelector('object').setAttribute('data','/denied');true");
    wait(&owner, &mut page, |p| p.remote_frames().is_empty() && !p.frames_loading());
    assert_eq!(*broker.requests.lock().unwrap(), ["https://owner.test/redirect"]);
}

#[test]
fn remote_frames_only_create_a_lazy_renderer_after_the_frame_approaches() {
    let (mut owner, broker) = isolated(OWNER);
    let mut page = owner.load_html(r#"
        <div style="height:6000px"></div>
        <iframe loading=lazy src="https://child.test/lazy"></iframe>"#, url(OWNER), VIEW);
    owner.tick(&mut page);
    assert!(page.remote_frames().is_empty());
    owner.set_page_scroll(&mut page, 0., 5900.);
    let frame = first(&owner, &mut page);
    assert_eq!(frame.request.url.path, "/lazy");
    assert!(broker.requests.lock().unwrap().is_empty());
}

#[test]
fn remote_frames_release_post_after_handoff_and_never_resubmit_on_resize() {
    let (mut owner, broker) = isolated(OWNER);
    let mut page = owner.load_html(r#"<iframe name="dest" width=200></iframe>
        <form target="dest" method="post" action="https://child.test/save"><input name=x></form>"#,
        url(OWNER), VIEW);
    // The form's "x=" prefix counts toward the 512 KiB transport limit.
    check(&owner, &mut page, "document.querySelector('input').value='x'.repeat(524286);document.querySelector('form').submit();true");
    let sent = first(&owner, &mut page);
    assert!(!sent.placement_only);
    assert_eq!(sent.request.body.as_ref().unwrap().data.len(), 512 * 1024);
    let original = Arc::downgrade(&sent.request);
    assert!(Arc::ptr_eq(&sent.request, &page.remote_frames()[0].request));
    assert!(!page.release_remote_request(sent.id, sent.navigation + 1));
    assert!(Arc::ptr_eq(&sent.request, &page.remote_frames()[0].request));
    assert!(page.release_remote_request(sent.id, sent.navigation));
    assert!(!page.release_remote_request(sent.id, sent.navigation));
    check(&owner, &mut page, "document.querySelector('iframe').style.width='350px';true");
    wait(&owner, &mut page, |p| p.remote_frames().iter().any(|f| f.rect.w == 350.));
    let placement = page.remote_frames().remove(0);
    assert!(placement.placement_only);
    assert_eq!((placement.id, placement.navigation), (sent.id, sent.navigation));
    assert_eq!(placement.request.url, sent.request.url);
    assert_eq!(placement.request.method, "POST");
    assert_eq!(placement.request.dest, Destination::IFrame);
    assert!(placement.request.body.is_none());
    assert_eq!(sent.request.body.as_ref().unwrap().data.len(), 512 * 1024);
    drop(sent);
    assert!(original.upgrade().is_none());
    owner.remote_frame_loaded(&mut page, placement.id, placement.navigation);
    wait(&owner, &mut page, |p| !p.frames_loading());
    check(&owner, &mut page, "document.querySelector('input').value='next';document.querySelector('form').submit();true");
    wait(&owner, &mut page, |p| p.remote_frames().iter().any(|f| f.navigation != placement.navigation));
    let next = page.remote_frames().remove(0);
    assert_eq!(next.id, placement.id);
    assert!(!page.release_remote_request(placement.id, placement.navigation));
    assert!(!next.placement_only);
    assert_eq!(next.request.body.as_ref().unwrap().data, b"x=next");
    assert!(broker.requests.lock().unwrap().is_empty());
}

#[test]
fn remote_frames_reject_oversized_post_before_handoff() {
    let (mut owner, broker) = isolated(OWNER);
    let mut page = owner.load_html(r#"<iframe name="dest"></iframe>
        <form target="dest" method="post" action="https://child.test/save"><input name=x></form>"#,
        url(OWNER), VIEW);
    check(&owner, &mut page, "document.querySelector('input').value='x'.repeat(524287);document.querySelector('form').submit();true");
    wait(&owner, &mut page, |p| !p.frames_loading() || !p.remote_frames().is_empty());
    assert!(page.remote_frames().is_empty());
    assert!(broker.requests.lock().unwrap().is_empty());
}

#[test]
fn remote_frames_release_nested_get_without_losing_the_load_event() {
    let (mut owner, _) = isolated(OWNER);
    let mut page = owner.load_html(r#"<iframe srcdoc="<iframe src='https://child.test/nested'></iframe>"></iframe>"#,
        url(OWNER), VIEW);
    let sent = first(&owner, &mut page);
    assert_eq!(sent.ancestors, [OWNER, OWNER]);
    assert!(page.release_remote_request(sent.id, sent.navigation));
    let placement = page.remote_frames().remove(0);
    assert!(placement.placement_only);
    assert!(Arc::ptr_eq(&sent.request, &placement.request));
    owner.remote_frame_loaded(&mut page, sent.id, sent.navigation);
    wait(&owner, &mut page, |p| !p.frames_loading());
    assert!(page.remote_frames()[0].placement_only);
}
