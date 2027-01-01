//! Runtime opt-in only. A fake network broker records every actual request.
//! No external site, process launcher or platform-specific sandbox needed.
use rabbithole_engine::{remote_frame_color, Engine, Page, RemoteAnchor, RemoteFrame, RemoteMessage, RemoteUnder, UnderCanvas, Viewport, MAX_POLICIES, MAX_REMOTE_NAME, MAX_SOURCE_LIST, REMOTE_FRAME_REDIRECT};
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
        let mut headers = vec![("content-type".to_string(), "text/html".to_string())];
        if req.url.path == "/header" {
            headers.push(("content-security-policy".into(), req.url.query.clone().unwrap_or_default().replace('+', " ")));
        }
        Ok(BrokeredResponse {
            peer: None,
            url: url.clone(), status: 200, reason: None,
            headers,
            content_length: None, kind: ResponseType::Basic, url_list: vec![url],
            opaque: false, raw_head: None, abort: None,
            body: Box::new(std::io::Cursor::new(if req.url.path == "/script-frame" {
                b"<script>top.postMessage('U4','*')</script>".to_vec()
            } else { b"<body>local".to_vec() })),
        })
    }

    fn read_file(&self, _: &Url) -> Result<Response, FetchError> { panic!("unexpected local file") }
    fn websocket_connect(&self, _: &Url, _: &[String], _: &rabbithole_engine::net::Initiator) -> Result<BrokeredSocket, String> {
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
fn opaque_frame_messages_require_a_wildcard_down_and_report_null_up() {
    let (mut owner, _) = isolated(OWNER);
    let mut parent = owner.load_html(r#"<iframe sandbox="allow-scripts" src="https://child.test"></iframe>
        <script>var replies=[];
        addEventListener('message', e => replies.push([e.origin, e.source === frames[0], e.data.answer]));
        </script>"#, url(OWNER), VIEW);
    let frame = first(&owner, &mut parent);
    assert!(frame.origin_sandboxed && !frame.scripts_disabled);
    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(frame.ancestors.clone(), false, true);
    let mut page = child.load_html(r#"<script>
        var count=0;
        addEventListener('message', e => {
            count++;
            if (e.source === parent && e.origin === 'https://owner.test')
                e.source.postMessage({answer:e.data + 1}, e.origin);
        });
    </script>"#, url(CHILD), VIEW);
    check(&owner, &mut parent, "frames[0].postMessage(41,'*'); true");
    owner.tick(&mut parent);
    let mut msg = owner.take_remote_messages().remove(0);
    assert_eq!((msg.id, msg.navigation), (frame.id, frame.navigation));
    msg.id = 0;
    msg.navigation = 0;
    for target in ["/", CHILD, OWNER, "null"] {
        child.deliver_remote_message(&mut page, RemoteMessage {target_origin: target.into(), ..msg.clone()}, OWNER.into());
    }
    child.deliver_remote_message(&mut page, msg.clone(), CHILD.into());
    check(&child, &mut page, "count===0");
    child.deliver_remote_message(&mut page, msg, OWNER.into());
    child.tick(&mut page);
    check(&child, &mut page, "count===1");
    let mut replies = child.take_remote_messages();
    assert_eq!(replies.len(), 1);
    let mut reply = replies.remove(0);
    assert_eq!(reply.target_origin, OWNER);
    reply.id = frame.id;
    reply.navigation = frame.navigation;
    owner.deliver_remote_message(&mut parent, reply.clone(), CHILD.into());
    owner.deliver_remote_message(&mut parent, RemoteMessage {navigation: frame.navigation + 1, ..reply.clone()}, "null".into());
    owner.deliver_remote_message(&mut parent, RemoteMessage {target_origin: "/".into(), ..reply.clone()}, "null".into());
    check(&owner, &mut parent, "replies.length===0");
    owner.deliver_remote_message(&mut parent, reply, "null".into());
    check(&owner, &mut parent, "replies.length===1 && replies[0].join()==='null,true,42'");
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
fn opaque_frame_root_can_run_scripts_without_a_site_origin_or_storage() {
    for site in [CHILD, OWNER] {
        let (mut child, _) = isolated(site);
        let ordinary = child.loader.load_html("<body>ordinary", url(site), VIEW);
        child.set_remote_parent(vec![OWNER.into()], false, true);
        child.disable_remote_forms();
        child.restrict_remote_sandbox(rabbithole_engine::script::SANDBOX_NO_MODALS);
        assert!(!child.allows_remote_response(&ordinary));
        let mut response = child.loader.load_html("<body>isolated", url(site), VIEW);
        assert!(child.allows_remote_response(&response));
        response.x_frame_options = Some("DENY".into());
        assert!(!child.allows_remote_response(&response));
        let mut page = child.load_html(r#"<form action="/next"></form><script>
            var ran = self.origin;
            function denied(f) {
                try { f(); return false } catch (e) { return e.name === 'SecurityError' }
            }
        </script>"#, url(site), VIEW);
        assert_eq!(page.client().origin().as_deref(), Some("null"));
        check(&child, &mut page, r#"ran === 'null' && parent !== self && top === parent &&
            denied(() => document.cookie) && denied(() => {document.cookie = 'sample=1'}) &&
            denied(() => localStorage) && denied(() => sessionStorage) &&
            denied(() => indexedDB.open('sample')) && denied(() => {document.domain = 'test'})"#);
        let (_, outcome) = child.eval_with_outcome(&mut page, "document.querySelector('form').submit(); window.open('/new','_blank')");
        assert!(outcome.navigation.is_none() && outcome.new_windows.is_empty());
    }
}

#[test]
fn opaque_frame_root_still_needs_script_permission() {
    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(vec![OWNER.into()], true, true);
    let response = child.loader.load_html("<script>document.title='ran'</script>", url(CHILD), VIEW);
    assert!(child.allows_remote_response(&response));
    let page = child.load_html("<title>initial</title><script>document.title='ran'</script>", url(CHILD), VIEW);
    assert_eq!(page.title, "initial");
    assert_eq!(page.client().origin().as_deref(), Some("null"));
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
    let message = |data: &str| RemoteMessage {id: 0, navigation: 0, data: data.into(), target_origin: CHILD.into(), ..Default::default()};
    for packet in [
        r#"{"t":"msg","d":"42","ports":["foreign"]}"#,
        "@s,l1:0\n42",
        "@d,l1:0\n42",
        "@d,r1,r1\n42",
        "@d,r2\n{\"t\":\"port\",\"i\":1}",
        "@d,r3\n{\"t\":\"port\",\"i\":\"0\"}",
        "@d,r4\n{\"t\":\"pl\",\"id\":0}",
        r#"{"t":"msg","d":"{\"t\":\"pl\",\"id\":0}","ports":[]}"#,
        r#"{"t":"msg","d":"{\"t\":\"ta\",\"k\":\"Array\",\"id\":0}","ports":[]}"#,
        r#"{"t":"msg","d":"{\"t\":\"a\",\"id\":0,\"v\":[],\"l\":999}","ports":[]}"#,
    ] {
        child.deliver_remote_message(&mut page, message(packet), OWNER.into());
    }
    // A view over anything but a buffer would be read as a length.
    check(&child, &mut page, "var errors=0;addEventListener('messageerror',()=>errors++);true");
    for packet in [
        r#"{"t":"msg","d":"{\"t\":\"ta\",\"k\":\"Uint8Array\",\"id\":0,\"b\":1000000000,\"o\":0}","ports":[]}"#,
        r#"{"t":"msg","d":"{\"t\":\"ta\",\"k\":\"Uint8Array\",\"id\":0,\"b\":{\"t\":\"a\",\"id\":1,\"v\":[],\"l\":0},\"o\":0}","ports":[]}"#,
        r#"{"t":"msg","d":"{\"t\":\"ta\",\"k\":\"constructor\",\"id\":0,\"v\":[]}","ports":[]}"#,
        r#"{"t":"msg","d":"{\"t\":\"ck\",\"id\":0,\"v\":{}}","ports":[]}"#,
    ] {
        child.deliver_remote_message(&mut page, message(packet), OWNER.into());
    }
    check(&child, &mut page, "count===0 && errors===4");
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

/// The sandbox of the frame's own response adds to that of its iframe: a
/// popup has to be allowed by both, and to leave both.
#[test]
fn a_remote_frames_response_can_only_take_popups_away() {
    const KEEPS: &str = "sandbox+allow-scripts+allow-same-origin+allow-popups";
    const LEAVES: &str = "sandbox+allow-scripts+allow-same-origin+allow-popups+allow-popups-to-escape-sandbox";
    for (allowed, header, asks) in [
        (true, "default-src+*", true),
        (true, LEAVES, true),
        (true, KEEPS, false),
        (true, "sandbox+allow-scripts+allow-same-origin", false),
        (false, LEAVES, false),
        (false, "default-src+*", false),
    ] {
        let (mut child, _) = isolated(CHILD);
        child.set_remote_parent(vec![OWNER.into()], false, false);
        if allowed { child.allow_remote_popups(); }
        let mut page = child.load(&format!("{CHILD}/header?{header}"), VIEW).unwrap();
        let (value, outcome) = child.eval_with_outcome(&mut page, "window.open('/popup','_blank')===null");
        assert_eq!(value, "true", "{allowed} {header}");
        assert_eq!(outcome.new_windows.len(), usize::from(asks), "{allowed} {header}");
    }
}

#[test]
fn a_remote_frame_asks_for_popups_only_if_they_leave_its_sandbox() {
    for (sandbox, asks) in [
        ("", true),
        ("sandbox='allow-scripts allow-same-origin'", false),
        ("sandbox='allow-scripts allow-same-origin allow-popups'", false),
        ("sandbox='allow-scripts allow-same-origin allow-popups allow-popups-to-escape-sandbox'", true),
    ] {
        let (mut owner, _) = isolated(OWNER);
        let mut page = owner.load_html(&format!("<iframe {sandbox} src='https://child.test'></iframe>"), url(OWNER), VIEW);
        let frame = first(&owner, &mut page);
        assert_eq!(frame.popups_disabled, !asks, "{sandbox}");
        let (mut child, _) = isolated(CHILD);
        child.set_remote_parent(frame.ancestors, false, false);
        if !frame.popups_disabled { child.allow_remote_popups(); }
        let mut page = child.load_html("<iframe src='https://other.test'></iframe>", url(CHILD), VIEW);
        // What the frame's own frame may do follows from it.
        assert_eq!(first(&child, &mut page).popups_disabled, !asks, "{sandbox}");
        let (value, outcome) = child.eval_with_outcome(&mut page, "window.open('/popup','_blank')===null");
        assert_eq!(value, "true");
        assert_eq!(outcome.new_windows.len(), usize::from(asks), "{sandbox}");
    }
}

#[test]
fn a_remote_frame_goes_to_other_programs_only_if_its_sandbox_allows_it() {
    for (sandbox, disabled) in [
        ("", false),
        ("sandbox='allow-scripts allow-same-origin'", true),
        ("sandbox='allow-same-origin allow-popups'", false),
        ("sandbox='allow-same-origin allow-top-navigation'", false),
        ("sandbox='allow-same-origin allow-top-navigation-by-user-activation'", false),
        ("sandbox='allow-same-origin allow-top-navigation-to-custom-protocols'", false),
    ] {
        let (mut owner, _) = isolated(OWNER);
        let mut page = owner.load_html(&format!("<iframe {sandbox} src='https://child.test'></iframe>"), url(OWNER), VIEW);
        assert_eq!(first(&owner, &mut page).apps_disabled, disabled, "{sandbox}");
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
    for bad in [vec!["*".into(); MAX_POLICIES + 1], vec!["* ".repeat(MAX_SOURCE_LIST / 2 + 1)], vec!["* ;".into()], vec!["".into()]] {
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
fn opaque_http_frames_leave_the_owner_before_loading_resources_or_scripts() {
    for shared in [false, true] {
        let (mut owner, broker) = isolated(OWNER);
        owner.shared_frame_agents = shared;
        let mut page = owner.load_html(r#"
            <iframe sandbox="allow-scripts" srcdoc="<img src='/probe'><script>parent.postMessage('bad','*')</script>"></iframe>
            <iframe sandbox src="/secret"></iframe>
            <iframe src="data:text/html,<img src='https://child.test/probe'>"></iframe>
            <iframe sandbox="allow-scripts" src="https://child.test/opaque"></iframe>
            <script>var messages=0;addEventListener('message',()=>messages++)</script>"#, url(OWNER), VIEW);
        wait(&owner, &mut page, |p| p.remote_frames().len() == 2);
        let frames = page.remote_frames();
        assert!(frames.iter().all(|f| f.origin_sandboxed && f.forms_disabled && f.popups_disabled));
        assert!(frames.iter().any(|f| f.request.url.origin() == OWNER && f.scripts_disabled));
        assert!(frames.iter().any(|f| f.request.url.origin() == CHILD && !f.scripts_disabled));
        for descriptor in frames {
            owner.remote_frame_loaded(&mut page, descriptor.id, descriptor.navigation);
        }
        wait(&owner, &mut page, |p| !p.frames_loading());
        check(&owner, &mut page, "messages===0 && Array.from(document.querySelectorAll('iframe')).every(f=>f.contentDocument===null)");
        assert!(broker.requests.lock().unwrap().is_empty());
    }
}

#[test]
fn opaque_frame_same_site_form_and_relaxation_need_a_new_document() {
    let (mut owner, broker) = isolated(OWNER);
    let mut page = owner.load_html(r#"<iframe name="dest" sandbox="allow-scripts allow-forms" src="/first"></iframe>
        <form target="dest" method="post" action="/save"><input name=x value=42></form>"#, url(OWNER), VIEW);
    let first_load = first(&owner, &mut page);
    assert!(first_load.origin_sandboxed && !first_load.forms_disabled);
    owner.remote_frame_loaded(&mut page, first_load.id, first_load.navigation);
    check(&owner, &mut page, "var f=document.querySelector('iframe'); document.querySelector('form').submit(); true");
    wait(&owner, &mut page, |p| p.remote_frames().iter().any(|f| f.request.method == "POST"));
    let post = page.remote_frames().remove(0);
    assert_eq!(post.id, first_load.id);
    assert_ne!(post.navigation, first_load.navigation);
    assert!(post.origin_sandboxed);
    assert_eq!(post.request.body.as_ref().unwrap().data, b"x=42");
    owner.remote_frame_loaded(&mut page, post.id, post.navigation);
    check(&owner, &mut page, "f.removeAttribute('sandbox'); f.contentDocument === null");
    assert!(first(&owner, &mut page).origin_sandboxed);
    assert!(broker.requests.lock().unwrap().is_empty());
    check(&owner, &mut page, "f.src='/ordinary'; true");
    wait(&owner, &mut page, |p| !p.frames_loading() && p.remote_frames().is_empty());
    check(&owner, &mut page, "f.contentDocument !== null");
    assert!(broker.requests.lock().unwrap().iter().any(|url| url.ends_with("/ordinary")));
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
    assert!(!frames[1].interactive && !frames[2].interactive);
    // An opacity:0 ancestor no longer hides the frame (its matte composes it
    // to nothing); a visibility:hidden box still has no visible clip.
    assert!(frames[1].clip.is_empty());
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

const LEAF: &str = "https://leaf.test";

#[test]
fn remote_descendants_message_the_top_and_get_replies_through_event_source() {
    let (mut top, _) = isolated(OWNER);
    let mut top_page = top.load_html(r#"<iframe src='https://child.test'></iframe><script>
        var got=[];
        addEventListener('message',e=>{
            got.push(e.data+'@'+e.origin);
            if(String(e.data).startsWith('m')) e.source.postMessage('re:'+e.data,e.origin);
        });</script>"#, url(OWNER), VIEW);
    let a = first(&top, &mut top_page);
    let (mut mid, _) = isolated(CHILD);
    mid.set_remote_parent(a.ancestors.clone(), false, false);
    let mut mid_page = mid.load_html("<iframe src='https://leaf.test'></iframe>", url(CHILD), VIEW);
    let b = first(&mid, &mut mid_page);
    assert_eq!(b.ancestors, [CHILD, OWNER]);
    let (mut leaf, _) = isolated(LEAF);
    leaf.set_remote_parent(b.ancestors.clone(), false, false);
    let mut leaf_page = leaf.load_html(r#"<script>var replies=[];
        addEventListener('message',e=>replies.push(e.data+'@'+e.origin+'@'+(e.source===top)+'@'+(e.source===window.top)));
        for(var i=0;i<30;i++) top.postMessage('m'+i,'*');
        top.postMessage('bad','https://wrong.test');
        top.postMessage('exact','https://owner.test');
        top.postMessage('slash','/');
        parent.postMessage('mid-only','*');
        </script>"#, url(LEAF), VIEW);
    leaf.tick(&mut leaf_page);
    let outgoing = leaf.take_remote_messages();
    assert_eq!(outgoing.len(), 34);
    let hops: Vec<_> = outgoing.iter().map(|m| (m.id, m.navigation, m.hop, m.desc)).collect();
    assert!(hops[..33].iter().all(|h| *h == (0, 0, 1, 0)), "{hops:?}");
    assert_eq!(hops[33], (0, 0, 0, 0));

    // Browser side: levels 1.. land in the top renderer, naming the leaf's token.
    let token = 77;
    let mut delivered = 0;
    for m in outgoing.iter().filter(|m| m.hop == 1).cloned() {
        top.deliver_remote_message(&mut top_page, RemoteMessage { id: a.id, navigation: a.navigation, hop: 0, desc: token, ..m }, LEAF.into());
        delivered += 1;
    }
    assert_eq!(delivered, 33);
    top.tick(&mut top_page);
    // Order is kept, the mismatched targetOrigin is dropped, "/" never matches.
    let expect = (0..30).map(|i| format!("'m{i}@https://leaf.test'")).chain(["'exact@https://leaf.test'".to_string()]).collect::<Vec<_>>().join(",");
    check(&top, &mut top_page, &format!("JSON.stringify(got)===JSON.stringify([{expect}].map(s=>s))"));
    // Replies name the same descendant, so the leaf sees the top as its source.
    let replies = top.take_remote_messages();
    assert_eq!(replies.len(), 30);
    assert!(replies.iter().all(|m| (m.id, m.navigation, m.hop, m.desc) == (a.id, a.navigation, 0, token)), "{replies:?}");
    for m in replies {
        leaf.deliver_remote_message(&mut leaf_page, RemoteMessage { id: 0, navigation: 0, hop: 1, desc: 0, ..m }, OWNER.into());
    }
    leaf.tick(&mut leaf_page);
    check(&leaf, &mut leaf_page, "replies.length===30 && replies.every((r,i)=>r==='re:m'+i+'@https://owner.test@true@true')");
    // A stale navigation, a bad hop or a wrong sender origin never reach the page.
    let base = RemoteMessage { id: 0, navigation: 0, data: r#"{"t":"msg","d":"1","ports":[]}"#.into(), target_origin: "*".into(), hop: 1, ..Default::default() };
    leaf.deliver_remote_message(&mut leaf_page, RemoteMessage { hop: 2, ..base.clone() }, OWNER.into());
    leaf.deliver_remote_message(&mut leaf_page, base.clone(), CHILD.into());
    leaf.deliver_remote_message(&mut leaf_page, RemoteMessage { desc: 5, ..base.clone() }, OWNER.into());
    check(&leaf, &mut leaf_page, "replies.length===30");
    top.deliver_remote_message(&mut top_page, RemoteMessage { id: a.id, navigation: a.navigation + 1, desc: token, hop: 0, ..base.clone() }, LEAF.into());
    top.deliver_remote_message(&mut top_page, RemoteMessage { id: a.id, navigation: a.navigation, desc: token, hop: 1, ..base.clone() }, LEAF.into());
    top.tick(&mut top_page);
    check(&top, &mut top_page, "got.length===31");
}

#[test]
fn remote_children_of_local_frames_message_each_local_ancestor() {
    let (mut top, _) = isolated(OWNER);
    let mut top_page = top.load_html(r#"<iframe srcdoc="<iframe src='https://child.test'></iframe><script>
            window.mlog=[];
            addEventListener('message',e=>{mlog.push('mid:'+e.data+'@'+e.origin);
                e.source.postMessage('from-mid','*');});
        </script>"></iframe><script>
        var log=[];
        addEventListener('message',e=>{log.push('top:'+e.data+'@'+e.origin);
            e.source.postMessage('from-top','*');});</script>"#, url(OWNER), VIEW);
    let frame = first(&top, &mut top_page);
    assert_eq!(frame.ancestors, [OWNER, OWNER]);
    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(frame.ancestors.clone(), false, false);
    let mut child_page = child.load_html(r#"<script>var seen=[];
        addEventListener('message',e=>seen.push(e.data+'@'+e.origin+'@'+(e.source===parent)+'@'+(e.source===top)));
        parent.postMessage('p','*'); top.postMessage('t','*');</script>"#, url(CHILD), VIEW);
    child.tick(&mut child_page);
    let out = child.take_remote_messages();
    assert_eq!(out.iter().map(|m| (m.id, m.hop, m.desc)).collect::<Vec<_>>(), [(0, 0, 0), (0, 1, 0)]);
    for m in out {
        // The owner of the remote child is the middle frame: hop 0 is that
        // frame, hop 1 the root. Both live in this renderer.
        top.deliver_remote_message(&mut top_page, RemoteMessage { id: frame.id, navigation: frame.navigation, ..m }, CHILD.into());
    }
    top.tick(&mut top_page);
    check(&top, &mut top_page, "log.join()==='top:t@https://child.test' && frames[0].mlog.join()==='mid:p@https://child.test'");
    // Each local ancestor replies with its own level above the owner.
    let replies = top.take_remote_messages();
    assert_eq!(replies.iter().map(|m| (m.id, m.navigation, m.hop, m.desc, m.data.contains("from-mid"))).collect::<Vec<_>>(),
        [(frame.id, frame.navigation, 0, 0, true), (frame.id, frame.navigation, 1, 0, false)]);
    for m in replies {
        child.deliver_remote_message(&mut child_page, RemoteMessage { id: 0, navigation: 0, ..m }, OWNER.into());
    }
    child.tick(&mut child_page);
    check(&child, &mut child_page, "seen.length===2 && seen.includes('from-top@https://owner.test@false@true') && seen.includes('from-mid@https://owner.test@true@false')");
}

#[test]
fn local_frames_of_a_remote_child_post_to_remote_ancestors() {
    let (mut top, _) = isolated(OWNER);
    let mut top_page = top.load_html(r#"<iframe src='https://child.test'></iframe><script>var got=[];
        addEventListener('message',e=>got.push(e.data+'@'+e.origin));</script>"#, url(OWNER), VIEW);
    let a = first(&top, &mut top_page);
    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(a.ancestors.clone(), false, false);
    let mut child_page = child.load_html(r#"<iframe srcdoc="<script>top.postMessage('deep','*')</script>"></iframe>
        <script>top.postMessage('root','*')</script>"#, url(CHILD), VIEW);
    child.tick(&mut child_page);
    child.tick(&mut child_page);
    let out = child.take_remote_messages();
    assert_eq!(out.len(), 2, "{out:?}");
    let by = |data: &str| out.iter().find(|m| m.data.contains(data)).unwrap().clone();
    assert_eq!((by("root").hop, by("deep").hop), (0, 0));
    for m in out {
        top.deliver_remote_message(&mut top_page, RemoteMessage { id: a.id, navigation: a.navigation, ..m }, CHILD.into());
    }
    check(&top, &mut top_page, "got.slice().sort().join()==='deep@https://child.test,root@https://child.test'");
}

#[test]
fn remote_messages_with_wild_hops_or_tokens_are_ignored_without_panicking() {
    let (mut top, _) = isolated(OWNER);
    let mut top_page = top.load_html("<iframe src='https://child.test'></iframe><script>var n=0;addEventListener('message',()=>n++)</script>", url(OWNER), VIEW);
    let a = first(&top, &mut top_page);
    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(a.ancestors.clone(), false, false);
    let mut child_page = child.load_html("<script>var n=0;addEventListener('message',()=>n++)</script>", url(CHILD), VIEW);
    let data = r#"{"t":"msg","d":"1","ports":[]}"#;
    for hop in [1, 2, 5, 100, i32::MAX as u32, 1 << 31, u32::MAX] {
        for (id, navigation) in [(0, 0), (a.id, a.navigation)] {
            for desc in [0, 1, u64::MAX] {
                let m = RemoteMessage { id, navigation, data: data.into(), target_origin: "*".into(), hop, desc, ..Default::default() };
                child.deliver_remote_message(&mut child_page, m.clone(), OWNER.into());
                top.deliver_remote_message(&mut top_page, m, CHILD.into());
            }
        }
    }
    // Only hop 0 of the real frame could ever reach a page; descriptors above name none.
    check(&child, &mut child_page, "n===0");
    check(&top, &mut top_page, "n===0");
}

#[test]
fn only_local_frames_of_the_roots_own_origin_may_post_to_remote_ancestors() {
    let (mut top, _) = isolated(OWNER);
    let mut top_page = top.load_html("<iframe src='https://child.test'></iframe>", url(OWNER), VIEW);
    let a = first(&top, &mut top_page);
    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(a.ancestors.clone(), false, false);
    let mut child_page = child.load_html(r#"
        <iframe sandbox="allow-scripts" srcdoc="<script>top.postMessage('S1','*')</script>"></iframe>
        <iframe sandbox="allow-scripts allow-same-origin" srcdoc="<script>top.postMessage('SS2','*')</script>"></iframe>
        <iframe src="data:text/html,<script>top.postMessage('D3','*')</script>"></iframe>
        <iframe src="https://sub.child.test/script-frame"></iframe>
        <iframe srcdoc="<script>top.postMessage('M5','*')</script>"></iframe>
        <script>top.postMessage('R0','*')</script>"#, url(CHILD), VIEW);
    for _ in 0..20 { child.tick(&mut child_page); std::thread::sleep(Duration::from_millis(5)); }
    let sent: Vec<String> = child.take_remote_messages().into_iter().map(|m| m.data).collect();
    let has = |name: &str| sent.iter().any(|d| d.contains(name));
    // The root and frames of exactly its origin; a sandbox that keeps the origin counts.
    assert!(has("R0") && has("M5") && has("SS2"), "{sent:?}");
    // An opaque sandbox, a data: frame and a same-site frame of another origin cannot speak as the root.
    for spoof in ["S1", "D3", "U4"] {
        assert!(!has(spoof), "{spoof} leaked: {sent:?}");
    }
}

#[test]
fn replies_to_a_local_subframe_sender_reach_that_subframe_and_not_the_root() {
    let (mut top, _) = isolated(OWNER);
    let mut top_page = top.load_html(r#"<iframe src='https://child.test'></iframe><script>
        addEventListener('message',e=>e.source.postMessage('reply:'+e.data,e.origin));</script>"#, url(OWNER), VIEW);
    let a = first(&top, &mut top_page);
    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(a.ancestors.clone(), false, false);
    let mut child_page = child.load_html(r#"<script>var rootGot=[],subGot=[];
        addEventListener('message',e=>rootGot.push(e.data));</script>
        <iframe srcdoc="<script>addEventListener('message',e=>parent.subGot.push(e.data+'@'+e.origin));top.postMessage('S0','*')</script>"></iframe>"#, url(CHILD), VIEW);
    for _ in 0..10 { child.tick(&mut child_page); std::thread::sleep(Duration::from_millis(5)); }
    let out = child.take_remote_messages();
    assert_eq!(out.len(), 1, "{out:?}");
    assert_ne!(out[0].frame, 0, "the sender is a subframe");
    for m in out {
        top.deliver_remote_message(&mut top_page, RemoteMessage { id: a.id, navigation: a.navigation, ..m }, CHILD.into());
    }
    top.tick(&mut top_page);
    let replies = top.take_remote_messages();
    assert_eq!(replies.len(), 1);
    assert_ne!(replies[0].frame, 0, "the reply names the subframe");
    let reply = replies[0].clone();
    child.deliver_remote_message(&mut child_page, RemoteMessage { id: 0, navigation: 0, ..reply.clone() }, OWNER.into());
    check(&child, &mut child_page, "subGot.length===1 && subGot[0]==='reply:S0@https://owner.test' && rootGot.length===0");
    // A forged frame id: not in the tree, or the opaque/other-origin kind, reaches nothing.
    for frame in [u64::MAX, 1, a.id] {
        child.deliver_remote_message(&mut child_page, RemoteMessage { id: 0, navigation: 0, frame, ..reply.clone() }, OWNER.into());
    }
    check(&child, &mut child_page, "subGot.length===1 && rootGot.length===0");
}

/// An advertisement fills its frame because the frame element takes the
/// margins of the document inside away.
#[test]
fn a_frame_element_sets_the_body_margins_of_its_document_in_either_process() {
    use rabbithole_engine::FrameMargins;
    let margins = "(d=>{const s=getComputedStyle(d.body);return [s.marginTop,s.marginRight,s.marginBottom,s.marginLeft].join()})";
    let (mut top, _) = isolated(OWNER);
    let mut page = top.load_html(r#"<body leftmargin=3 rightmargin=4 marginheight=5><iframe src="https://child.test" marginwidth=0 marginheight=12></iframe>
        <iframe id=a marginwidth=0 marginheight=0 srcdoc="<body>"></iframe><iframe id=b marginwidth=1 srcdoc="<body marginwidth=7 topmargin=x>"></iframe>
        <iframe id=c srcdoc="<body>"></iframe>"#, url(OWNER), VIEW);
    check(&top, &mut page, &format!("{margins}(document)==='5px,8px,5px,3px'"));
    check(&top, &mut page, &format!("document.body.setAttribute('marginwidth','20'), {margins}(document)==='5px,20px,5px,20px'"));
    let sent = first(&top, &mut page);
    assert_eq!(sent.margins, FrameMargins { width: Some(0), height: Some(12) });
    for _ in 0..20 { top.tick(&mut page); std::thread::sleep(Duration::from_millis(5)); }
    let inside = format!("[a,b,c].map(f=>f.contentDocument.body.attributes.length+':'+{margins}(f.contentDocument)).join(' ')");
    check(&top, &mut page, &format!("{inside}==='0:0px,0px,0px,0px 2:8px,7px,8px,7px 0:8px,8px,8px,8px'"));

    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(sent.ancestors.clone(), false, false);
    child.set_remote_frame_margins(sent.margins);
    let mut page = child.load_html("<iframe id=i srcdoc='<body>'></iframe>", url(CHILD), VIEW);
    check(&child, &mut page, &format!("{margins}(document)==='12px,0px,12px,0px' && {margins}(i.contentDocument)==='8px,8px,8px,8px'"));
}

#[test]
fn remote_siblings_are_bound_to_the_announced_origin_and_document() {
    use rabbithole_engine::RemoteSibling;
    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(vec![OWNER.into()], false, false);
    child.set_remote_frame_name("current".into());
    let view = |token| vec![
        RemoteSibling { token, name: "neighbor".into() },
        RemoteSibling { token: 0, name: "current".into() },
    ];
    child.set_remote_siblings(CHILD.into(), view(5));
    let mut page = child.load_html(r#"<script>
        var first = parent.frames.neighbor, received = 0;
        addEventListener('message', e => {
            if (e.source === parent.frames.neighbor && e.data === 42) received++;
        });
    </script>"#, url(CHILD), VIEW);
    check(&child, &mut page, "name==='current' && first===parent[0] && parent[1]===window && first.parent===parent && first!==window");
    let send = |token| RemoteMessage {
        sibling: token, target_origin: CHILD.into(), data: r#"{"t":"msg","d":"42","ports":[]}"#.into(),
        ..Default::default()
    };
    child.deliver_remote_message(&mut page, send(5), OWNER.into());
    child.deliver_remote_message(&mut page, send(7), CHILD.into());
    child.deliver_remote_message(&mut page, RemoteMessage { frame: 1, ..send(5) }, CHILD.into());
    child.deliver_remote_message(&mut page, RemoteMessage { target_origin: OWNER.into(), ..send(5) }, CHILD.into());
    check(&child, &mut page, "received === 0");
    child.deliver_remote_message(&mut page, send(5), CHILD.into());
    child.set_remote_siblings(CHILD.into(), view(5));
    check(&child, &mut page, "received===1 && first===parent.frames.neighbor && !first.closed");
    child.set_remote_siblings(CHILD.into(), view(12));
    check(&child, &mut page, "first.closed && first!==parent.frames.neighbor");
    child.deliver_remote_message(&mut page, send(5), CHILD.into());
    check(&child, &mut page, "received===1");
    child.deliver_remote_message(&mut page, send(12), CHILD.into());
    check(&child, &mut page, "received===2");
    child.set_remote_siblings(OWNER.into(), view(12));
    check(&child, &mut page, "parent.length===1 && parent[0]===window");
    child.deliver_remote_message(&mut page, send(12), CHILD.into());
    check(&child, &mut page, "received===2");
}

// ---- Mattes: how the owner's painting combines with a remote frame ----

use rabbithole_engine::gfx::{Color, Rect};
use rabbithole_engine::{MatteThrough, RemoteMatte};

const MATTE_CSS: &str = "*{margin:0;border:0}iframe{display:block;width:200px;height:100px}";

fn matte_page(view: Viewport, body: &str) -> (Engine, Page, RemoteFrame) {
    let (mut owner, _) = isolated(OWNER);
    let mut page = owner.load_html(&format!("<style>{MATTE_CSS}</style>{body}"), url(OWNER), view);
    let frame = first(&owner, &mut page);
    (owner, page, frame)
}

/// The owner's raster like the browser's page raster (white, background, items).
fn composed(page: &Page, scale: f32, scroll: (f32, f32), w: u32, h: u32) -> Canvas {
    let mut cv = Canvas::new(w, h);
    cv.clear(Color::WHITE);
    if page.background.a == 255 { cv.fill_rect(Rect::new(0., 0., w as f32, h as f32), page.background); }
    cv.push_transform([scale, 0., 0., scale, 0., 0.]);
    rabbithole_engine::layout::paint::paint_items_region(&page.display_list.items, &mut cv, &page.fonts, scroll.0, scroll.1,
        Rect::new(0., 0., w as f32 / scale, h as f32 / scale), (0., 0.));
    cv.pop_transform();
    cv
}

/// Where the browser puts the frame's top-left corner (device px).
fn placement(page: &Page, id: u64, scale: f32, scroll: (f32, f32)) -> (i32, i32) {
    let layer = page.remote_frame_layers().into_iter().find(|l| l.id == id).unwrap();
    let d = layer.anchor.offset(scroll);
    (((layer.rect.x - (scroll.0 - d.0)) * scale).round() as i32, ((layer.rect.y - (scroll.1 - d.1)) * scale).round() as i32)
}

fn mattes(page: &mut Page, scale: f32, scroll: (f32, f32), w: u32, h: u32) -> Vec<RemoteMatte> {
    page.remote_frame_mattes(scale, scroll, (w, h))
}

/// `(K, T per channel)` of the matte pixel at the frame-relative device pixel (x, y).
fn matte_at(m: &RemoteMatte, x: i32, y: i32) -> ([u32; 3], [u32; 3]) {
    let (i, j) = (x - m.offset.0, y - m.offset.1);
    assert!(i >= 0 && j >= 0 && (i as u32) < m.width && (j as u32) < m.height, "({x},{y}) outside the matte {m:?}");
    let k = (j as u32 * m.width + i as u32) as usize;
    let p = m.pixels[k];
    let t = match &m.tint {
        Some(tint) => [(tint[k] >> 16) & 255, (tint[k] >> 8) & 255, tint[k] & 255],
        None => [p >> 24; 3],
    };
    ([(p >> 16) & 255, (p >> 8) & 255, p & 255], t)
}

fn near(a: u32, b: u32, tolerance: u32) -> bool { a.abs_diff(b) <= tolerance }

/// K + T * marker must be the owner's normal pixel, everywhere in the matte.
fn assert_matte_matches_paint(page: &Page, m: &RemoteMatte, scale: f32, scroll: (f32, f32), w: u32, h: u32) {
    assert_matte_matches_paint_within(2, page, m, scale, scroll, w, h);
}

fn assert_matte_matches_paint_within(most: u32, page: &Page, m: &RemoteMatte, scale: f32, scroll: (f32, f32), w: u32, h: u32) {
    let cv = composed(page, scale, scroll, w, h);
    let (ox, oy) = placement(page, m.id, scale, scroll);
    let marker = remote_frame_color(m.id);
    let mut checked = 0;
    for j in 0..m.height as i32 {
        for i in 0..m.width as i32 {
            let (x, y) = (ox + m.offset.0 + i, oy + m.offset.1 + j);
            let d = cv.data[y as usize * w as usize + x as usize];
            let (k, t) = matte_at(m, x - ox, y - oy);
            for (c, s) in [16u32, 8, 0].into_iter().enumerate() {
                let expected = (k[c] + (t[c] * ((marker >> s) & 255) + 127) / 255).min(255);
                assert!(near((d >> s) & 255, expected, most), "pixel ({x},{y}) channel {c}: painted {:#x}, K {} T {} marker {:#x}", (d >> s) & 255, k[c], t[c], (marker >> s) & 255);
            }
            checked += 1;
        }
    }
    assert!(checked > 0);
}

#[test]
fn a_translucent_overlay_over_a_frame_gets_a_matte_with_its_transmittance() {
    let (_owner, mut page, frame) = matte_page(VIEW, r#"<iframe src="https://child.test/a"></iframe>
        <div style="position:absolute;left:0;top:0;width:420px;height:260px;background:rgba(0,0,0,.2);pointer-events:none"></div>"#);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1);
    let m = &found[0];
    assert_eq!(m.id, frame.id);
    assert_eq!((m.width, m.height), (200, 100));
    assert!(m.tint.is_none() && m.occluders.is_empty());
    for (x, y) in [(0, 0), (100, 50), (199, 99)] {
        let (k, t) = matte_at(m, x, y);
        assert!(k.iter().all(|&v| v <= 1) && t.iter().all(|&v| near(v, 204, 2)), "{x},{y}: {k:?} {t:?}");
    }
    assert_matte_matches_paint(&page, m, 1., (0., 0.), 420, 260);
}

#[test]
fn an_overlay_covering_part_of_a_frame_leaves_the_rest_fully_transmitting() {
    let (_owner, mut page, _) = matte_page(VIEW, r#"<iframe src="https://child.test/a"></iframe>
        <div style="position:absolute;left:100px;top:0;width:300px;height:260px;background:rgba(0,0,0,.2);pointer-events:none"></div>"#);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1);
    let m = &found[0];
    let (k, t) = matte_at(m, 50, 50);
    assert!(k == [0; 3] && t == [255; 3], "{k:?} {t:?}");
    let (k, t) = matte_at(m, 150, 50);
    assert!(k.iter().all(|&v| v <= 1) && t.iter().all(|&v| near(v, 204, 2)), "{k:?} {t:?}");
    assert_matte_matches_paint(&page, m, 1., (0., 0.), 420, 260);
}

#[test]
fn a_frame_in_an_opacity_group_is_reported_and_composed_with_that_opacity() {
    let (_owner, mut page, frame) = matte_page(VIEW, r#"<div style="opacity:.5"><iframe src="https://child.test/a"></iframe></div>"#);
    let layer = page.remote_frame_layers().remove(0);
    assert!(!layer.clip.is_empty());
    assert_eq!((layer.clip.w, layer.clip.h), (200., 100.));
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1);
    let (k, t) = matte_at(&found[0], 100, 50);
    assert!(t.iter().all(|&v| near(v, 128, 2)) && k.iter().all(|&v| near(v, 127, 2)), "{k:?} {t:?}");
    assert_eq!(found[0].id, frame.id);
    assert_matte_matches_paint(&page, &found[0], 1., (0., 0.), 420, 260);
}

/// A translucent canvas background is one of the items: painted under them as
/// well, the matte would not be of the page the browser shows, which then puts
/// nothing of the frame in its place.
#[test]
fn a_frame_in_an_opacity_group_over_a_translucent_canvas_background_is_composed() {
    for on in ["html", "body"] {
        let (engine, mut page, _) = matte_page(VIEW, &format!(r#"<style>{on}{{background:rgba(255,0,0,.5)}}</style><div style="opacity:.5"><iframe src="https://child.test/a"></iframe></div>"#));
        assert_eq!(page.background.a, 128, "{on}");
        let found = mattes(&mut page, 1., (0., 0.), 420, 260);
        assert_eq!(found.len(), 1, "{on}");
        assert_matte_matches_paint(&page, &found[0], 1., (0., 0.), 420, 260);
        let (shown, compared) = (composed(&page, 1., (0., 0.), 420, 260), &mut Canvas::new(420, 260));
        engine.render(&page, compared, 0., 0.);
        assert!(shown.data == compared.data, "{on}: the page is painted otherwise");
    }
}

#[test]
fn a_rounded_clip_around_a_frame_leaves_transparent_corners() {
    let (_owner, mut page, _) = matte_page(VIEW, r#"<div style="width:200px;height:100px;border-radius:50px;overflow:hidden"><iframe src="https://child.test/a"></iframe></div>"#);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1);
    let m = &found[0];
    assert_eq!(matte_at(m, 0, 0).1, [0; 3]);
    assert_eq!(matte_at(m, 199, 99).1, [0; 3]);
    assert_eq!(matte_at(m, 100, 50).1, [255; 3]);
    assert_matte_matches_paint(&page, m, 1., (0., 0.), 420, 260);
}

#[test]
fn a_clip_path_around_a_frame_reports_it_with_the_shape_coverage() {
    let (_owner, mut page, _) = matte_page(VIEW, r#"<div style="width:200px;height:100px;clip-path:circle(40px at 100px 50px)"><iframe src="https://child.test/a"></iframe></div>"#);
    let layer = page.remote_frame_layers().remove(0);
    assert!(!layer.clip.is_empty() && layer.clip.w <= 200.);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1);
    assert_eq!(matte_at(&found[0], 100, 50).1, [255; 3]);
    assert_eq!(matte_at(&found[0], 61, 11).1, [0; 3]);
    assert_matte_matches_paint(&page, &found[0], 1., (0., 0.), 420, 260);
}

#[test]
fn a_fixed_overlay_over_a_fixed_frame_follows_the_scroll() {
    let (owner, mut page, frame) = matte_page(VIEW, r#"<main style="height:5000px"></main>
        <iframe style="position:fixed;left:20px;top:30px" src="https://child.test/a"></iframe>
        <div style="position:fixed;left:0;top:0;width:420px;height:260px;background:rgba(0,0,0,.2);pointer-events:none"></div>"#);
    for scroll in [0., 300.5, 1234.25] {
        owner.set_page_scroll(&mut page, 0., scroll);
        owner.flush_display_list(&mut page);
        let found = mattes(&mut page, 1., (0., scroll), 420, 260);
        assert_eq!(found.len(), 1, "scroll {scroll}");
        assert_eq!(found[0].id, frame.id);
        let (_, t) = matte_at(&found[0], 100, 50);
        assert!(t.iter().all(|&v| near(v, 204, 2)));
        assert_matte_matches_paint(&page, &found[0], 1., (0., scroll), 420, 260);
    }
}

#[test]
fn a_frame_with_nothing_above_it_has_no_matte_and_pages_without_frames_none_either() {
    let (_owner, mut page, _) = matte_page(VIEW, r#"<iframe src="https://child.test/a"></iframe>
        <div style="position:absolute;left:0;top:120px;width:420px;height:100px;background:rgba(0,0,0,.2)">below the frame</div>"#);
    assert!(mattes(&mut page, 1., (0., 0.), 420, 260).is_empty());
    assert!(mattes(&mut page, 2., (0., 0.), 840, 520).is_empty());
    let (mut owner, _) = isolated(OWNER);
    let mut plain = owner.load_html("<p>text</p><div style='opacity:.5'>x</div>", url(OWNER), VIEW);
    owner.flush_display_list(&mut plain);
    assert!(mattes(&mut plain, 1., (0., 0.), 420, 260).is_empty());
}

#[test]
fn only_overlays_that_receive_pointer_events_occlude_the_frame() {
    let overlay = |extra: &str| format!(r#"<iframe src="https://child.test/a"></iframe>
        <div style="position:absolute;left:60px;top:20px;width:80px;height:50px;background:rgba(0,0,0,.2);{extra}"></div>"#);
    let (_owner, mut page, _) = matte_page(VIEW, &overlay(""));
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].occluders, vec![(60, 20, 80, 50)]);
    // Without pointer events the overlay only tints: the frame keeps the input.
    let (_owner, mut page, _) = matte_page(VIEW, &overlay("pointer-events:none"));
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1);
    assert!(found[0].occluders.is_empty());
    // A clickable layer that paints nothing still needs the matte for its occluder.
    let (_owner, mut page, _) = matte_page(VIEW, r#"<iframe src="https://child.test/a"></iframe>
        <div style="position:absolute;left:0;top:0;width:50px;height:50px"></div>"#);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].occluders, vec![(0, 0, 50, 50)]);
    assert!(page.remote_frame_layers()[0].interactive);
}

/// `T = 0` at every pixel of the matte: nothing of the frame shows.
fn shows_nothing(m: &RemoteMatte) -> bool {
    (m.offset.1..m.offset.1 + m.height as i32).all(|y| (m.offset.0..m.offset.0 + m.width as i32).all(|x| matte_at(m, x, y).1 == [0; 3]))
}

/// The occluders of the one matte of `body` (a 200x100 frame at the top left), or None without a matte.
fn occluders_of(body: &str) -> Option<Vec<(i32, i32, u32, u32)>> {
    let (_owner, mut page, _) = matte_page(VIEW, body);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert!(found.len() <= 1, "{found:?}");
    found.first().map(|m| m.occluders.clone())
}

#[test]
fn only_what_lies_above_the_frame_and_takes_the_pointer_occludes_it() {
    let frame = r#"<iframe style="position:absolute;left:0;top:0" src="https://child.test/a"></iframe>"#;
    let at = |style: &str| format!(r#"{frame}<div style="position:absolute;left:30px;top:10px;width:60px;height:40px;{style}"></div>"#);
    // Above the frame in paint order, whether it paints (a background) or nothing at all.
    assert_eq!(occluders_of(&at("")), Some(vec![(30, 10, 60, 40)]));
    assert_eq!(occluders_of(&at("background:transparent")), Some(vec![(30, 10, 60, 40)]));
    assert_eq!(occluders_of(&at("background:#c33")), Some(vec![(30, 10, 60, 40)]));
    // A sibling before the frame in the DOM lies below it.
    assert_eq!(occluders_of(&format!(r#"<div style="position:absolute;left:30px;top:10px;width:60px;height:40px;background:rgba(0,0,0,.2)"></div>{frame}"#)), None);
    // z-index puts it below, or above, whatever the DOM order says.
    let z = |frame_z: i32, over_z: i32| format!(r#"<iframe style="position:absolute;left:0;top:0;z-index:{frame_z}" src="https://child.test/a"></iframe>
        <div style="position:absolute;left:30px;top:10px;width:60px;height:40px;z-index:{over_z};background:rgba(0,0,0,.2)"></div>"#);
    assert_eq!(occluders_of(&z(2, 1)), None);
    assert_eq!(occluders_of(&z(1, 2)), Some(vec![(30, 10, 60, 40)]));
    // A wrapper that ignores the pointer does not occlude; a child that takes it does, alone.
    assert_eq!(occluders_of(&format!(r#"{frame}<div style="position:absolute;left:0;top:0;width:200px;height:100px;pointer-events:none;background:rgba(0,0,0,.2)">
        <div style="position:absolute;left:10px;top:20px;width:50px;height:30px;pointer-events:auto"></div></div>"#)), Some(vec![(10, 20, 50, 30)]));
}

#[test]
fn a_frame_the_owner_never_paints_gets_a_blind_matte_without_any_raster() {
    // Opacity 0 skips the subtree: no placeholder is painted, K is the owner's own pixel and nothing of the
    // frame shows, yet nothing above takes the pointer. One run, no raster: the browser leaves the pixels alone.
    let body = r#"<iframe style="position:absolute;left:0;top:0;opacity:0" src="https://child.test/a"></iframe>"#;
    let (_owner, mut page, frame) = matte_page(VIEW, body);
    let before = page.matte_rasters();
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(page.matte_rasters(), before, "no region was rastered");
    assert_eq!(found.len(), 1);
    let m = &found[0];
    assert_eq!((m.id, m.through), (frame.id, MatteThrough::Blind));
    assert!(m.occluders.is_empty() && m.xform.is_none() && m.tint.is_none());
    assert_eq!((m.width, m.height, m.pixels.runs().len()), (200, 100, 1));
    assert!(page.remote_frame_layers()[0].interactive);
    // A filter that hides it is skipped like opacity 0.
    let filtered = body.replace("opacity:0", "filter:opacity(0)");
    let (_owner, mut page, frame) = matte_page(VIEW, &filtered);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!((found.len(), found[0].id, found[0].through), (1, frame.id, MatteThrough::Blind));
    // An owner element above that takes the pointer is still an occluder.
    let covered = format!(r#"{body}<div style="position:absolute;left:30px;top:10px;width:60px;height:40px"></div>"#);
    let (_owner, mut page, _) = matte_page(VIEW, &covered);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!((found[0].through, found[0].occluders.clone()), (MatteThrough::Blind, vec![(30, 10, 60, 40)]));
    // A clip-path or rounded shape cuts the frame: the owner keeps its input and no matte is made.
    for style in ["clip-path:circle(40px at 100px 50px)", "border-radius:50px"] {
        let (_owner, mut page, _) = matte_page(VIEW, &format!(r#"<iframe style="position:absolute;left:0;top:0;opacity:0;{style}" src="https://child.test/a"></iframe>"#));
        assert!(mattes(&mut page, 1., (0., 0.), 420, 260).is_empty(), "{style}");
    }
}

#[test]
fn a_frame_the_owner_covers_but_does_not_block_lets_the_pointer_through() {
    // A layer that ignores the pointer hides the frame (T = 0) with nothing above it taking
    // the pointer: through = Clear. The pixels stay as painted, nothing is made up.
    let frame = r#"<iframe style="position:absolute;left:0;top:0;STYLE" src="https://child.test/a"></iframe>"#;
    for (style, overlay) in [("", r#"<div style="position:absolute;left:0;top:0;width:200px;height:100px;background:#c33;pointer-events:none"></div>"#)] {
        let (_owner, mut page, frame) = matte_page(VIEW, &format!("{}{overlay}", frame.replace("STYLE", style)));
        let found = mattes(&mut page, 1., (0., 0.), 420, 260);
        assert_eq!(found.len(), 1, "{style}");
        assert_eq!((found[0].id, found[0].through), (frame.id, MatteThrough::Clear), "{style}");
        assert!(found[0].occluders.is_empty() && shows_nothing(&found[0]), "{style}");
    }
    // A mask that hides the right half: only that half shows nothing, and the owner's input is not taken there.
    let masked = frame.replace("STYLE", "mask-image:linear-gradient(to right,#000 50%,transparent 50%)");
    let (_owner, mut page, _) = matte_page(VIEW, &masked);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].through, MatteThrough::Clear);
    assert_eq!((matte_at(&found[0], 50, 50).1, matte_at(&found[0], 150, 50).1), ([255; 3], [0; 3]));
}

#[test]
fn a_shape_that_cuts_the_frame_keeps_the_owner_in_charge_of_what_it_hides() {
    // The T = 0 of a clip-path or a rounded clip is outside the shape, where the owner has the pointer.
    for style in ["clip-path:circle(0)", "clip-path:inset(50%)", "clip-path:circle(40px at 100px 50px)", "border-radius:60px"] {
        let (_owner, mut page, _) = matte_page(VIEW, &format!(r#"<iframe style="position:absolute;left:0;top:0;{style}" src="https://child.test/a"></iframe>"#));
        let found = mattes(&mut page, 1., (0., 0.), 420, 260);
        assert!(found.iter().all(|m| m.through == MatteThrough::No), "{style}: {found:?}");
    }
    let rounded = r#"<div style="position:absolute;left:0;top:0;width:200px;height:100px;border-radius:50px;overflow:hidden"><iframe src="https://child.test/a"></iframe></div>"#;
    let (_owner, mut page, _) = matte_page(VIEW, rounded);
    assert!(mattes(&mut page, 1., (0., 0.), 420, 260).iter().all(|m| m.through == MatteThrough::No));
}

#[test]
fn a_multiply_blended_overlay_gives_the_matte_a_per_channel_tint() {
    let (_owner, mut page, _) = matte_page(VIEW, r#"<iframe src="https://child.test/a"></iframe>
        <div style="position:absolute;left:0;top:0;width:420px;height:260px;background:#ff8000;mix-blend-mode:multiply;pointer-events:none"></div>"#);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1);
    let m = &found[0];
    assert!(m.tint.is_some());
    let (k, t) = matte_at(m, 100, 50);
    assert!(k == [0; 3] && near(t[0], 255, 2) && near(t[1], 128, 2) && near(t[2], 0, 2), "{k:?} {t:?}");
    assert_matte_matches_paint(&page, m, 1., (0., 0.), 420, 260);
}

#[test]
fn mattes_line_up_with_the_normal_paint_at_scales_and_fractional_scrolls() {
    let body = r#"<main style="height:4000px"></main>
        <iframe style="position:absolute;left:33px;top:141px" src="https://child.test/a"></iframe>
        <div style="position:absolute;left:10px;top:120px;width:300px;height:160px;background:linear-gradient(rgba(0,0,0,0),rgba(20,60,200,.7));pointer-events:none"></div>
        <div style="position:fixed;left:50px;top:20px;width:90px;height:400px;opacity:.4;background:#c03030;pointer-events:none"></div>"#;
    let (owner, mut page, _) = matte_page(VIEW, body);
    for (scale, scroll) in [(1., (0., 0.)), (1., (0., 61.5)), (2., (0., 0.)), (2., (0., 61.3)), (1.5, (0., 70.25))] {
        owner.set_page_scroll(&mut page, 0., scroll.1);
        owner.flush_display_list(&mut page);
        let (w, h) = ((420. * scale) as u32, (260. * scale) as u32);
        let found = mattes(&mut page, scale, scroll, w, h);
        assert_eq!(found.len(), 1, "scale {scale} scroll {scroll:?}");
        assert_matte_matches_paint(&page, &found[0], scale, scroll, w, h);
    }
}

#[test]
fn mattes_at_the_viewport_edges_and_partly_scrolled_out_line_up_with_the_paint() {
    let body = r#"<main style="height:4000px"></main>
        <iframe style="position:absolute;left:260px;top:190px" src="https://child.test/a"></iframe>
        <iframe style="position:absolute;left:30px;top:120px" src="https://child.test/b"></iframe>
        <div style="position:absolute;left:0;top:0;width:420px;height:4000px;background:rgba(10,90,30,.35);pointer-events:none"></div>"#;
    let (owner, mut page, _) = matte_page(VIEW, body);
    wait(&owner, &mut page, |p| p.remote_frames().len() == 2);
    for (scale, scroll) in [(1., (0., 0.)), (2., (0., 0.)), (1., (0., 70.)), (2., (0., 123.7)), (1.5, (0., 150.5))] {
        owner.set_page_scroll(&mut page, 0., scroll.1);
        owner.flush_display_list(&mut page);
        let (w, h) = ((420. * scale) as u32, (260. * scale) as u32);
        let found = mattes(&mut page, scale, scroll, w, h);
        assert!(!found.is_empty(), "scale {scale} scroll {scroll:?}");
        for m in &found { assert_matte_matches_paint(&page, m, scale, scroll, w, h); }
        // The viewport clips the matte: the frame at the right and bottom edge is cut.
        let cut = found.iter().any(|m| {
            let (ox, oy) = placement(&page, m.id, scale, scroll);
            (m.width as i32) < (200. * scale) as i32 || (m.height as i32) < (100. * scale) as i32 || ox + m.offset.0 < 0 || oy + m.offset.1 < 0
        });
        if scroll.1 > 100. || scale == 1. && scroll.1 == 0. { assert!(cut, "scale {scale} scroll {scroll:?}"); }
    }
}

// ---- Mattes of a remote frame inside a local same-origin child document ----

/// The owner embeds a same-origin srcdoc frame (300x160) whose document is
/// `inner`, which embeds the remote frame.
fn nested_page(view: Viewport, inner: &str, owner_extra: &str) -> (Engine, Page, RemoteFrame) {
    let doc = format!("<style>*{{margin:0;border:0}}iframe{{display:block;width:200px;height:100px}}</style>{inner}").replace('"', "&quot;");
    let body = format!(r#"<iframe style="width:300px;height:160px" srcdoc="{doc}"></iframe>{owner_extra}"#);
    let (owner, mut page, frame) = matte_page(view, &body);
    settle(&owner, &mut page);
    (owner, page, frame)
}

/// Let the local child paint and the owner install its raster.
fn settle(owner: &Engine, page: &mut Page) {
    for _ in 0..40 {
        owner.tick(page);
        owner.flush_display_list(page);
        owner.present(page);
        std::thread::sleep(Duration::from_millis(2));
    }
}

const DIM: &str = r#"<div style="position:fixed;left:0;top:0;width:420px;height:260px;background:rgba(0,0,0,.2);pointer-events:none"></div>"#;

#[test]
fn an_owner_dimmer_over_a_local_child_composes_the_remote_frame_inside_it() {
    let (_owner, mut page, frame) = nested_page(VIEW, r#"<iframe src='https://child.test/a'></iframe>"#, DIM);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1, "{:?}", page.remote_frame_layers());
    let m = &found[0];
    assert_eq!(m.id, frame.id);
    assert_eq!((m.width, m.height), (200, 100));
    for (x, y) in [(0, 0), (100, 50), (199, 99)] {
        let (k, t) = matte_at(m, x, y);
        assert!(k.iter().all(|&v| v <= 1) && t.iter().all(|&v| near(v, 204, 2)), "{x},{y}: {k:?} {t:?}");
    }
    assert_matte_matches_paint(&page, m, 1., (0., 0.), 420, 260);
}

#[test]
fn a_dimmer_inside_the_local_child_composes_the_remote_frame_under_it() {
    let inner = r#"<iframe src='https://child.test/a'></iframe>
        <div style='position:absolute;left:0;top:0;width:300px;height:160px;background:rgba(0,0,0,.2);pointer-events:none'></div>"#;
    let (_owner, mut page, _) = nested_page(VIEW, inner, "");
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1, "{:?}", page.remote_frame_layers());
    let (k, t) = matte_at(&found[0], 100, 50);
    assert!(k.iter().all(|&v| v <= 1) && t.iter().all(|&v| near(v, 204, 2)), "{k:?} {t:?}");
    assert_matte_matches_paint(&page, &found[0], 1., (0., 0.), 420, 260);
}

#[test]
fn dimmers_at_both_levels_multiply_and_survive_scroll_in_the_owner() {
    let inner = r#"<iframe src='https://child.test/a'></iframe>
        <div style='position:absolute;left:0;top:0;width:300px;height:160px;background:rgba(0,0,0,.2);pointer-events:none'></div>"#;
    let owner_extra = format!(r#"<main style="height:3000px"></main>{DIM}"#);
    let (owner, mut page, _) = nested_page(VIEW, inner, &owner_extra);
    for scroll in [0., 7.5] {
        owner.set_page_scroll(&mut page, 0., scroll);
        owner.flush_display_list(&mut page);
        let found = mattes(&mut page, 1., (0., scroll), 420, 260);
        assert_eq!(found.len(), 1, "scroll {scroll}");
        let (k, t) = matte_at(&found[0], 100, 40);
        assert!(k.iter().all(|&v| v <= 2) && t.iter().all(|&v| near(v, 163, 3)), "{k:?} {t:?}");
        assert_matte_matches_paint(&page, &found[0], 1., (0., scroll), 420, 260);
    }
}

#[test]
fn the_remote_frame_in_a_scrolled_local_child_is_composed_where_it_is() {
    let inner = r#"<div style="height:40px"></div><iframe src='https://child.test/a'></iframe><div style="height:900px"></div>"#;
    let (owner, mut page, frame) = nested_page(VIEW, inner, DIM);
    check(&owner, &mut page, "frames[0].scrollTo(0,15); true");
    settle(&owner, &mut page);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1, "{:?}", page.remote_frame_layers());
    assert_eq!(found[0].id, frame.id);
    let layer = page.remote_frame_layers().remove(0);
    assert_eq!(layer.rect.y, 25.0, "{layer:?}");
    assert_matte_matches_paint(&page, &found[0], 1., (0., 0.), 420, 260);
}

#[test]
fn a_clickable_owner_layer_above_a_local_child_occludes_its_remote_frame() {
    let click = r#"<div style="position:absolute;left:50px;top:20px;width:60px;height:40px"></div>"#;
    let (_owner, mut page, _) = nested_page(VIEW, r#"<iframe src='https://child.test/a'></iframe>"#, click);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1, "{:?}", page.remote_frame_layers());
    assert_eq!(found[0].occluders, vec![(50, 20, 60, 40)]);
}

#[test]
fn a_local_child_nothing_alters_needs_no_matte_for_its_remote_frame() {
    let (_owner, mut page, _) = nested_page(VIEW, r#"<iframe src='https://child.test/a'></iframe>"#, "");
    assert!(mattes(&mut page, 1., (0., 0.), 420, 260).is_empty());
}

#[test]
fn analytic_mattes_equal_the_rastered_ones_for_full_cover_overlays() {
    let overlays = [
        "background:rgba(0,0,0,.2)",
        "background:rgba(255,255,255,.55)",
        "background:rgba(12,200,99,.37)",
        "background:rgba(250,30,10,.9)",
        "background:rgba(3,4,5,.013)",
        "background:#336699",
        "background:rgba(0,0,0,0)",
    ];
    for (n, overlay) in overlays.iter().enumerate() {
        for fixed in [false, true] {
            let kind = if fixed { "fixed" } else { "absolute" };
            // Two stacked layers, one of them covering more than the viewport.
            let body = format!(r#"<main style="height:3000px"></main>
                <iframe style="position:absolute;left:33px;top:40px" src="https://child.test/a"></iframe>
                <div style="position:{kind};left:0;top:0;width:420px;height:260px;{overlay};pointer-events:none"></div>
                <div style="position:{kind};left:-5px;top:-5px;width:500px;height:300px;background:rgba(40,0,90,.21);pointer-events:none"></div>"#);
            let (owner, mut page, _) = matte_page(VIEW, &body);
            for (scale, scroll) in [(1., (0., 0.)), (1., (0., 12.5)), (2., (0., 0.)), (1.5, (0., 9.25)), (2., (0., 33.3))] {
                owner.set_page_scroll(&mut page, 0., scroll.1);
                owner.flush_display_list(&mut page);
                let dev = ((420. * scale) as u32, (260. * scale) as u32);
                let fast = page.remote_frame_mattes(scale, scroll, dev);
                let raster = page.remote_frame_mattes_raster(scale, scroll, dev);
                assert_eq!(fast, raster, "overlay {n} {kind} scale {scale} scroll {scroll:?}");
                if !fixed && scroll.1 == 0. && n != 6 { assert_eq!(fast.len(), 1); }
            }
        }
    }
}

#[test]
fn dimmers_over_frames_at_fractional_positions_equal_the_raster_and_stay_compact() {
    // Fractional frame boxes, a dimmer and a second tint over it (the fold of two rects), and
    // an overlay that reaches the viewport edge: every device scale a phone or a desktop has.
    let body = r#"<main style="height:4000px"></main>
        <iframe style="position:absolute;left:33.3px;top:41.7px;width:130.4px;height:77.9px" src="https://child.test/a"></iframe>
        <iframe style="position:absolute;left:210.45px;top:30.2px;width:150.6px;height:90.5px" src="https://child.test/b"></iframe>
        <div style="position:fixed;inset:0;background:rgba(0,0,0,.3);pointer-events:none"></div>
        <div style="position:fixed;left:-5px;top:-5px;width:450px;height:300px;background:rgba(20,80,200,.15);pointer-events:none"></div>"#;
    // The same with many items under and around the frames: text that touches the frames' edges (the
    // bands then have to be rastered whole), text, a shadow, a rotated gradient box and a rounded
    // clipped box that stay away from them.
    let near: String = (0..40).map(|i| format!(r#"<p style="position:absolute;left:{}px;top:{}px;margin:0;font-size:11px">line {i} of text behind and around the frames</p>"#, 4 + (i % 5) * 70, 2 + i * 3)).collect();
    let away = r#"<div style="position:absolute;left:20px;top:150px;width:60px;height:30px;box-shadow:3px 3px 6px #333;background:#c80"></div>
        <div style="position:absolute;left:300px;top:150px;width:60px;height:30px;transform:rotate(11deg);background:linear-gradient(#f00,#00f)"></div>
        <div style="position:absolute;left:100px;top:170px;width:90px;height:40px;overflow:hidden;border-radius:9px;background:#0a8">clipped text that overflows its small box</div>"#;
    let mut banded = [0; 2];
    for (variant, body) in [format!("{away}{body}"), format!("{near}{away}{body}")].iter().enumerate() {
        let (owner, mut page, _) = matte_page(VIEW, body);
        wait(&owner, &mut page, |p| p.remote_frames().len() == 2);
        for scale in [1.0f32, 1.5, 2.0, 2.625, 3.5] {
            for scroll in [0.0f32, 0.37, 13.3, 27.71] {
                owner.set_page_scroll(&mut page, 0., scroll);
                owner.flush_display_list(&mut page);
                let (w, h) = ((420. * scale).ceil() as u32, (260. * scale).ceil() as u32);
                let fast = page.remote_frame_mattes(scale, (0., scroll), (w, h));
                let raster = page.remote_frame_mattes_raster(scale, (0., scroll), (w, h));
                assert_eq!(fast.len(), 2, "variant {variant} scale {scale} scroll {scroll}");
                for (f, r) in fast.iter().zip(&raster) {
                    if f == r { continue; }
                    let (mut a, mut b) = (vec![0; f.pixels.len()], vec![0; r.pixels.len()]);
                    f.pixels.copy_to(0, &mut a);
                    r.pixels.copy_to(0, &mut b);
                    let at = a.iter().zip(&b).position(|(x, y)| x != y);
                    let w = f.width as usize;
                    panic!("variant {variant} scale {scale} scroll {scroll}: matte {} {}x{} at {:?}: first differing pixel {:?} (x {}, y {}): analytic {:#x}, raster {:#x}; {} pixels differ", f.id, f.width, f.height, f.offset, at, at.map_or(0, |i| i % w), at.map_or(0, |i| i / w), at.map_or(0, |i| a[i]), at.map_or(0, |i| b[i]), a.iter().zip(&b).filter(|(x, y)| x != y).count());
                }
                assert!(fast == raster, "variant {variant} scale {scale} scroll {scroll}: the analytic mattes differ from the raster");
                for m in &fast {
                    assert!(m.pixels.len() == (m.width * m.height) as usize);
                    // Dense, the matte would be one word per pixel; here a few runs per row at most.
                    if m.pixels.runs().len() <= 4 * m.height as usize + 16 { banded[variant] += 1; }
                }
            }
        }
    }
    assert!(banded[0] >= 30, "most mattes are a few runs per row: {} of 40", banded[0]);
    assert!(banded[1] >= 20, "and still when text lies around the frames: {} of 40", banded[1]);
}

#[test]
fn matte_cost_with_and_without_an_overlay() {
    use std::time::Instant;
    let big = Viewport { width: 1280., height: 800. };
    let frames: String = (0..6).map(|i| format!(r#"<iframe style="position:absolute;left:{}px;top:{}px;width:300px;height:200px" src="https://child.test/{i}"></iframe>"#, 20 + (i % 3) * 400, 40 + (i / 3) * 380)).collect();
    let overlay = r#"<div style="position:fixed;left:0;top:0;width:1280px;height:800px;background:rgba(0,0,0,.2);pointer-events:none"></div>"#;
    for (name, body) in [("overlay", format!("{frames}{overlay}")), ("plain", frames.clone())] {
        let (mut owner, _) = isolated(OWNER);
        let mut page = owner.load_html(&format!("<style>*{{margin:0;border:0}}</style>{body}"), url(OWNER), big);
        wait(&owner, &mut page, |p| p.remote_frames().len() == 6);
        for scale in [1.0f32, 2.0] {
            let dev = ((1280. * scale) as u32, (800. * scale) as u32);
            let t = Instant::now();
            let first = page.remote_frame_mattes(scale, (0., 0.), dev);
            let cold = t.elapsed();
            let t = Instant::now();
            for _ in 0..5 { page.remote_frame_mattes(scale, (0., 0.), dev); }
            let mean = t.elapsed() / 5;
            eprintln!("matte cost {name} scale {scale}: first {:?}, mean of 5 {:?}, {} mattes", cold, mean, first.len());
            // A different scroll defeats the cache: the cost of an uncached call.
            let t = Instant::now();
            for k in 0..5 { page.remote_frame_mattes(scale, (0., 0.25 * (k + 1) as f32), dev); }
            eprintln!("matte cost {name} scale {scale}: uncached mean of 5 {:?}", t.elapsed() / 5);
            // Whole device pixel scrolls: the painted frame stays on the pixel grid.
            let t = Instant::now();
            for k in 0..5 { page.remote_frame_mattes(scale, (0., (k + 1) as f32), dev); }
            eprintln!("matte cost {name} scale {scale}: uncached whole-pixel-scroll mean of 5 {:?}", t.elapsed() / 5);
            assert_eq!(first.len(), if name == "overlay" { 6 } else { 0 });
        }
    }
}

/// `cargo test --profile ci --features jit -p rabbithole-engine --test remote_frames matte_cost_on_the_dimmed -- --ignored --nocapture`:
/// six frames under a fixed 30% dimmer (the phone fixture) at the device scales of phones and desktops,
/// at whole and fractional scrolls. Prints the cost of an uncached `remote_frame_mattes` call
/// (milliseconds), the same page's cost when the answer is cached, and the bytes the mattes put on the wire.
#[test]
#[ignore]
fn matte_cost_on_the_dimmed_several_page() {
    use std::time::Instant;
    let frames: String = (0..6).map(|i| format!(r#"<iframe style="position:absolute;left:{}px;top:{}px;width:300px;height:200px" src="https://child.test/{i}"></iframe>"#, 10 + (i % 3) * 310, 10 + (i / 3) * 210)).collect();
    // `heavy` adds 1500 paragraphs of text under the frames: a display list of thousands of items.
    let text: String = (0..1500).map(|i| format!("<p style=\"position:absolute;left:5px;top:{}px;margin:0\">line {i} of an ordinary page with some words in it</p>", 450 + i * 14)).collect();
    for (heavy, scale) in [(false, 1.0f32), (false, 2.0), (false, 2.625), (true, 2.625)] {
        let body = format!(r#"{frames}<div style="position:fixed;inset:0;background:rgba(0,0,0,.3);pointer-events:none"></div><main style="height:1600px"></main>{}"#, if heavy { text.as_str() } else { "" });
        let (dw, dh) = (1080u32, 1800u32);
        let view = Viewport { width: dw as f32 / scale, height: dh as f32 / scale };
        let (mut owner, _) = isolated(OWNER);
        let mut page = owner.load_html(&format!("<style>*{{margin:0;border:0}}</style>{body}"), url(OWNER), view);
        wait(&owner, &mut page, |p| p.remote_frames().len() == 6);
        for (what, step) in [("whole-pixel scrolls", 1.0f32 / scale), ("fractional scrolls", 0.37 + 0.5 / scale)] {
            let n = 12;
            let t = Instant::now();
            let (mut bytes, mut count) = (0, 0);
            for k in 0..n {
                let m = page.remote_frame_mattes(scale, (0., step * (k + 1) as f32), (dw, dh));
                bytes = m.iter().map(|m| m.pixels.wire_bytes() + m.tint.as_ref().map_or(0, |t| t.wire_bytes())).sum::<usize>();
                count = m.len();
            }
            let uncached = t.elapsed().as_secs_f64() * 1e3 / n as f64;
            let t = Instant::now();
            for _ in 0..n { page.remote_frame_mattes(scale, (0., step * n as f32), (dw, dh)); }
            let cached = t.elapsed().as_secs_f64() * 1e3 / n as f64;
            println!("matte cost{} scale {scale} {what}: uncached {uncached:.3} ms, cached {cached:.3} ms, {count} mattes, {bytes} bytes of matte runs per frame", if heavy { " (heavy page)" } else { "" });
        }
    }
}

// ---- Frames under rotations, scales and skews ----

/// Check that the matte's map sends the viewport pixel a child point lands on back to that
/// child point: `forward` takes a point of the frame's box (CSS px) to the viewport (CSS px).
fn assert_warped(page: &mut Page, frame: &RemoteFrame, forward: &dyn Fn(f32, f32) -> (f32, f32), scale: f32, scroll: (f32, f32), what: &str) {
    let (w, h) = ((420. * scale) as u32, (260. * scale) as u32);
    let layer = page.remote_frame_layers().into_iter().find(|l| l.id == frame.id).unwrap();
    assert!(!layer.clip.is_empty() && layer.warped, "{what}: the frame is not hidden and is reported warped");
    let found = mattes(page, scale, scroll, w, h);
    assert_eq!(found.len(), 1, "{what}");
    let m = &found[0];
    let a = m.xform.unwrap_or_else(|| panic!("{what}: no map"));
    let (ox, oy) = placement(page, m.id, scale, scroll);
    for (cx, cy) in [(10., 10.), (100., 50.), (190., 90.), (20., 80.), (180., 15.)] {
        let (vx, vy) = forward(cx, cy);
        let (u, v) = ((vx - scroll.0) * scale - ox as f32, (vy - scroll.1) * scale - oy as f32);
        let (mx, my) = (a[0] * u + a[2] * v + a[4], a[1] * u + a[3] * v + a[5]);
        assert!((mx - cx * scale).abs() < 0.05 && (my - cy * scale).abs() < 0.05, "{what} scale {scale}: child ({cx},{cy}) -> ({mx},{my})");
    }
    // The coverage is the transformed box: pixels showing the child fully.
    let mut before = 0;
    let full = m.pixels.runs().iter().map(|&(end, p)| { let n = end - before; before = end; if p >> 24 >= 250 { n } else { 0 } }).sum::<u32>() as f32;
    let det = (forward(1., 0.).0 - forward(0., 0.).0) * (forward(0., 1.).1 - forward(0., 0.).1) - (forward(0., 1.).0 - forward(0., 0.).0) * (forward(1., 0.).1 - forward(0., 0.).1);
    let want = 200. * 100. * det.abs() * scale * scale;
    assert!((full - want).abs() < want * 0.05, "{what} scale {scale}: {full} pixels, expected about {want}");
    // Interior and empty pixels must be exact. The anti-aliased edge of a turned box is not
    // exactly linear in the frame's colour (the placeholder is resampled): the browser takes
    // 12 levels there, so only count the pixels beyond that.
    let cv = composed(page, scale, scroll, w, h);
    let marker = remote_frame_color(m.id);
    let (mut interior_bad, mut edge, mut edge_bad) = (0, 0, 0);
    for j in 0..m.height as i32 {
        for i in 0..m.width as i32 {
            let (x, y) = (ox + m.offset.0 + i, oy + m.offset.1 + j);
            let d = cv.data[y as usize * w as usize + x as usize];
            let (k, t) = matte_at(m, x - ox, y - oy);
            let off = (0..3).any(|c| { let s = [16u32, 8, 0][c]; !near((d >> s) & 255, (k[c] + (t[c] * ((marker >> s) & 255) + 127) / 255).min(255), if t[0] > 0 && t[0] < 250 { 12 } else { 2 }) });
            if t[0] > 0 && t[0] < 250 { edge += 1; edge_bad += off as u32; } else { interior_bad += off as u32; }
        }
    }
    assert_eq!(interior_bad, 0, "{what} scale {scale}");
    assert!(edge_bad * 20 <= edge.max(20), "{what} scale {scale}: {edge_bad} of {edge} edge pixels differ");
}

#[test]
fn rotated_scaled_and_skewed_frames_get_a_matte_with_the_inverse_map() {
    let (l, t) = (120f32, 90f32);
    let o = (l + 100., t + 50.);
    let about = move |m: [f32; 4], e: (f32, f32)| move |cx: f32, cy: f32| {
        let (x, y) = (l + cx - o.0, t + cy - o.1);
        (o.0 + m[0] * x + m[2] * y + e.0, o.1 + m[1] * x + m[3] * y + e.1)
    };
    let r = 15f32.to_radians();
    let cases: Vec<(&str, [f32; 4], (f32, f32))> = vec![
        ("rotate(15deg)", [r.cos(), r.sin(), -r.sin(), r.cos()], (0., 0.)),
        ("scale(1.5)", [1.5, 0., 0., 1.5], (0., 0.)),
        ("skewX(20deg)", [1., 0., 20f32.to_radians().tan(), 1.], (0., 0.)),
        ("matrix(1,.2,-.3,1,15,-10)", [1., 0.2, -0.3, 1.], (15., -10.)),
    ];
    for (css, m, e) in cases {
        let body = format!(r#"<main style="height:3000px"></main><iframe style="position:absolute;left:{l}px;top:{t}px;transform:{css}" src="https://child.test/a"></iframe>"#);
        let (owner, mut page, frame) = matte_page(VIEW, &body);
        for (scale, scroll) in [(1f32, (0f32, 0f32)), (2., (0., 0.)), (1., (0., 37.)), (1.5, (0., 20.5))] {
            owner.set_page_scroll(&mut page, 0., scroll.1);
            owner.flush_display_list(&mut page);
            let f = about(m, e);
            assert_warped(&mut page, &frame, &f, scale, scroll, css);
        }
    }
}

#[test]
fn nested_mattes_line_up_with_the_paint_at_device_scales() {
    let inner = "<div style='height:30px'></div><iframe style='margin-left:21px' src='https://child.test/a'></iframe>";
    for dpr in [2.0f32, 1.5] {
        let (mut owner, _) = isolated(OWNER);
        owner.set_device_pixel_ratio(dpr);
        let doc = format!("<style>*{{margin:0;border:0}}iframe{{display:block;width:200px;height:100px}}</style>{inner}").replace('"', "&quot;");
        let body = format!(r#"<style>{MATTE_CSS}</style><iframe style="width:300px;height:160px;margin:13px 0 0 17px" srcdoc="{doc}"></iframe><div style="position:absolute;left:0;top:0;width:420px;height:260px;opacity:.7;background:#a03060;pointer-events:none"></div>"#);
        let mut page = owner.load_html(&body, url(OWNER), VIEW);
        wait(&owner, &mut page, |p| !p.remote_frames().is_empty());
        settle(&owner, &mut page);
        let (w, h) = ((420. * dpr) as u32, (260. * dpr) as u32);
        let found = mattes(&mut page, dpr, (0., 0.), w, h);
        assert_eq!(found.len(), 1, "dpr {dpr}");
        assert_matte_matches_paint(&page, &found[0], dpr, (0., 0.), w, h);
    }
}

#[test]
fn a_frame_inside_a_transformed_ancestor_is_warped() {
    let (owner, mut page, frame) = matte_page(VIEW, r#"<div style="position:absolute;left:60px;top:40px;width:300px;height:200px;transform:rotate(-10deg) scale(.8)">
        <iframe style="position:absolute;left:20px;top:30px" src="https://child.test/a"></iframe></div>"#);
    owner.flush_display_list(&mut page);
    let layer = page.remote_frame_layers().remove(0);
    assert!(!layer.clip.is_empty());
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1);
    assert!(found[0].xform.is_some());
    assert_matte_matches_paint(&page, &found[0], 1., (0., 0.), 420, 260);
    // The map is the inverse of rotate(-10deg) scale(.8) about the ancestor's centre (210, 140).
    let (c, s) = (10f32.to_radians().cos(), -10f32.to_radians().sin());
    let fwd = |x: f32, y: f32| { let (x, y) = (x - 210., y - 140.); (210. + 0.8 * (c * x - s * y), 140. + 0.8 * (s * x + c * y)) };
    let (ox, oy) = placement(&page, frame.id, 1., (0., 0.));
    let a = found[0].xform.unwrap();
    let (vx, vy) = fwd(60. + 20. + 100., 40. + 30. + 50.);
    let (u, v) = (vx - ox as f32, vy - oy as f32);
    let (mx, my) = (a[0] * u + a[2] * v + a[4], a[1] * u + a[3] * v + a[5]);
    assert!((mx - 100.).abs() < 0.05 && (my - 50.).abs() < 0.05, "centre maps to ({mx},{my})");
}

#[test]
fn a_non_invertible_or_three_dimensional_transform_still_hides_the_frame() {
    for css in ["scale(0)", "perspective(400px) rotateY(40deg)"] {
        let body = format!(r#"<iframe style="position:absolute;left:100px;top:60px;transform:{css}" src="https://child.test/a"></iframe>"#);
        let (_owner, mut page, _) = matte_page(VIEW, &body);
        assert!(page.remote_frame_layers().iter().all(|l| l.clip.is_empty()), "{css}");
        assert!(mattes(&mut page, 1., (0., 0.), 420, 260).is_empty(), "{css}");
    }
}

#[test]
fn nested_mattes_at_fractional_offsets_of_the_local_child_line_up_at_the_edges() {
    // The local child is painted at half device pixels: its raster is resampled.
    let dpr = 1.5f32;
    let (mut owner, _) = isolated(OWNER);
    owner.set_device_pixel_ratio(dpr);
    let doc = "<style>*{margin:0;border:0}iframe{display:block;width:200px;height:100px}</style><div style='height:30px'></div><iframe style='margin-left:22px' src='https://child.test/a'></iframe>".replace('"', "&quot;");
    let body = format!(r#"<style>{MATTE_CSS}</style><iframe style="width:300px;height:160px;margin:17px 0 0 17px" srcdoc="{doc}"></iframe>{DIM}"#);
    let mut page = owner.load_html(&body, url(OWNER), VIEW);
    wait(&owner, &mut page, |p| !p.remote_frames().is_empty());
    settle(&owner, &mut page);
    let (w, h) = ((420. * dpr) as u32, (260. * dpr) as u32);
    let found = mattes(&mut page, dpr, (0., 0.), w, h);
    assert_eq!(found.len(), 1);
    assert_matte_matches_paint(&page, &found[0], dpr, (0., 0.), w, h);
}

#[test]
fn nested_matte_cost_is_bounded_and_cached() {
    use std::time::Instant;
    let big = Viewport { width: 1280., height: 800. };
    let doc = "<style>*{margin:0;border:0}</style><iframe style='width:300px;height:200px' src='https://child.test/a'></iframe>";
    let body = format!(r#"<iframe style="width:600px;height:400px" srcdoc="{doc}"></iframe><div style="position:fixed;left:0;top:0;width:1280px;height:800px;background:rgba(0,0,0,.2);pointer-events:none"></div>"#);
    for scale in [1.0f32, 2.0] {
        let (mut owner, _) = isolated(OWNER);
        owner.set_device_pixel_ratio(scale);
        let mut page = owner.load_html(&format!("<style>*{{margin:0;border:0}}</style>{body}"), url(OWNER), big);
        wait(&owner, &mut page, |p| p.remote_frames().len() == 1);
        settle(&owner, &mut page);
        let dev = ((1280. * scale) as u32, (800. * scale) as u32);
        let t = Instant::now();
        let first = page.remote_frame_mattes(scale, (0., 0.), dev);
        let cold = t.elapsed();
        let t = Instant::now();
        for _ in 0..5 { page.remote_frame_mattes(scale, (0., 0.), dev); }
        let mean = t.elapsed() / 5;
        let t = Instant::now();
        for k in 0..5 { page.remote_frame_mattes(scale, (0., 0.25 * (k + 1) as f32), dev); }
        let fractional = t.elapsed() / 5;
        let t = Instant::now();
        for k in 0..5 { page.remote_frame_mattes(scale, (0., (k + 1) as f32 * 3.0), dev); }
        eprintln!("nested matte cost scale {scale}: first {cold:?}, cached mean of 5 {mean:?}, uncached mean of 5 {fractional:?} (whole-pixel scroll {:?}), {} mattes", t.elapsed() / 5, first.len());
        assert_eq!(first.len(), 1);
    }
}

#[test]
fn nested_mattes_reusing_the_stand_in_rasters_equal_the_unoptimised_ones() {
    // Owner scrolls (also fractional ones) and the local child scrolls: the cached stand-in rasters
    // of the child must give the very mattes the always-rastered reference gives.
    for scale in [1.0f32, 1.5, 2.0, 2.625] {
        let (mut owner, _) = isolated(OWNER);
        owner.set_device_pixel_ratio(scale);
        let doc = "<style>*{margin:0;border:0}</style><div style='height:90px;background:#468'></div><p style='margin:0 0 0 11px;height:20px'>text</p><iframe style='display:block;margin-left:23px;width:200px;height:100px' src='https://child.test/a'></iframe><div style='height:900px'></div>".replace('"', "&quot;");
        let body = format!(r#"<style>*{{margin:0;border:0}}</style><iframe style="width:300px;height:260px;margin:13px 0 0 17px" srcdoc="{doc}"></iframe><div style="height:1500px"></div><div style="position:fixed;left:0;top:0;width:420px;height:300px;background:rgba(0,0,0,.2);pointer-events:none"></div>"#);
        let mut page = owner.load_html(&body, url(OWNER), VIEW);
        wait(&owner, &mut page, |p| !p.remote_frames().is_empty());
        settle(&owner, &mut page);
        let dev = ((420. * scale) as u32, (300. * scale) as u32);
        let mut compared = 0;
        for child_scroll in [0.0f32, 7.25, 30.5] {
            if child_scroll > 0.0 {
                let child = page.frames.children.iter_mut().find_map(|c| c.page.as_mut()).unwrap();
                owner.set_page_scroll(child, 0., child_scroll);
                settle(&owner, &mut page);
            }
            for scroll in [0.0f32, 0.3, 4.0, 17.5, 0.0] {
                owner.set_page_scroll(&mut page, 0., scroll);
                settle(&owner, &mut page);
                let fast = page.remote_frame_mattes(scale, (0., scroll), dev);
                let slow = page.remote_frame_mattes_raster(scale, (0., scroll), dev);
                assert_eq!(fast, slow, "scale {scale} child scroll {child_scroll} owner scroll {scroll}");
                compared += fast.len();
            }
        }
        assert!(compared > 0, "scale {scale}: no nested matte");
    }
}

#[test]
fn the_nested_stand_in_raster_cache_is_bounded_and_the_mattes_stay_equal() {
    // Three local children, each with a remote frame: six stand-in rasters could be kept (a black
    // and a white one per child), at most two are, within the byte budget; the mattes stay the reference's.
    let big = Viewport { width: 1280., height: 800. };
    let scale = 2.0f32;
    let doc = "<style>*{margin:0;border:0}</style><div style='height:20px;background:#468'></div><iframe style='display:block;width:200px;height:100px' src='https://child.test/a'></iframe>";
    let child = format!(r#"<iframe style="display:block;width:300px;height:200px" srcdoc="{doc}"></iframe>"#);
    let body = format!(r#"<style>*{{margin:0;border:0}}</style>{child}{child}{child}<div style="position:fixed;left:0;top:0;width:1280px;height:800px;background:rgba(0,0,0,.2);pointer-events:none"></div>"#);
    let (mut owner, _) = isolated(OWNER);
    owner.set_device_pixel_ratio(scale);
    let mut page = owner.load_html(&body, url(OWNER), big);
    wait(&owner, &mut page, |p| p.remote_frames().len() == 3);
    settle(&owner, &mut page);
    let dev = ((1280. * scale) as u32, (800. * scale) as u32);
    for scroll in [0.0f32, 0.25, 3.0, 0.5] {
        owner.set_page_scroll(&mut page, 0., scroll);
        settle(&owner, &mut page);
        let fast = page.remote_frame_mattes(scale, (0., scroll), dev);
        let slow = page.remote_frame_mattes_raster(scale, (0., scroll), dev);
        assert_eq!(fast.len(), 3, "scroll {scroll}");
        assert_eq!(fast, slow, "scroll {scroll}");
        let (entries, bytes) = page.nested_stand_in_stats();
        assert!(entries <= 2, "{entries} stand-in rasters cached");
        assert!(bytes <= 16 << 20, "{bytes} bytes cached");
    }
    assert!(page.nested_stand_in_stats().0 > 0, "the cache is used at all");

    // A child whose raster alone is over the budget (1300x900 at scale 2 is 18.7 MB) is not cached.
    let doc = "<style>*{margin:0;border:0}</style><iframe style='display:block;width:200px;height:100px' src='https://child.test/a'></iframe>";
    let body = format!(r#"<style>*{{margin:0;border:0}}</style><iframe style="display:block;width:1300px;height:900px" srcdoc="{doc}"></iframe><div style="position:fixed;left:0;top:0;width:1300px;height:800px;background:rgba(0,0,0,.2);pointer-events:none"></div>"#);
    let (mut owner, _) = isolated(OWNER);
    owner.set_device_pixel_ratio(scale);
    let mut page = owner.load_html(&body, url(OWNER), Viewport { width: 1300., height: 800. });
    wait(&owner, &mut page, |p| p.remote_frames().len() == 1);
    settle(&owner, &mut page);
    let dev = (2600, 1600);
    let fast = page.remote_frame_mattes(scale, (0., 0.), dev);
    let slow = page.remote_frame_mattes_raster(scale, (0., 0.), dev);
    assert_eq!(fast.len(), 1);
    assert_eq!(fast, slow);
    assert_eq!(page.nested_stand_in_stats(), (0, 0));
}

/// A document under a parent in another process has the features the browser
/// gave it and no others; the owner only reports what its elements say.
#[test]
fn remote_documents_use_only_the_features_the_browser_granted() {
    use rabbithole_engine::{delegated_features, ALL_FEATURES};
    let (mut owner, _) = isolated(OWNER);
    let mut parent_page = owner.load_html(
        "<iframe allow='camera; autoplay' allowfullscreen src='https://child.test'></iframe>", url(OWNER), VIEW);
    parent_page.permissions_policy = Some("geolocation=()".into());
    let frame = first(&owner, &mut parent_page);
    let container = &frame.containers[..];
    assert_eq!(container.len(), 1);
    assert_eq!(container[0].allow.as_deref(), Some("camera; autoplay"));
    assert!(container[0].allowfullscreen);
    assert_eq!(container[0].declared_origin, CHILD);
    assert_eq!(container[0].header.as_deref(), Some("geolocation=()"));

    let (mut child, _) = isolated(CHILD);
    child.set_remote_parent(frame.ancestors.clone(), false, false);
    let mut page = child.load_html("<iframe></iframe>", url(CHILD), VIEW);
    let may = "['camera','autoplay','fullscreen','microphone','clipboard-read','sync-xhr']\
        .filter(f => document.permissionsPolicy.allowsFeature(f)).join()";
    check(&child, &mut page, &format!("{may}===''"));
    child.set_remote_grant(delegated_features(ALL_FEATURES, None, container, &frame.ancestors, CHILD));
    check(&child, &mut page, &format!("{may}==='camera,autoplay,fullscreen,sync-xhr'"));
    // A local frame of that document is bounded by the same grant.
    check(&child, &mut page, "!frames[0].document.permissionsPolicy.allowsFeature('microphone')");
    page.permissions_policy = Some("camera=()".into());
    check(&child, &mut page, &format!("{may}==='autoplay,fullscreen,sync-xhr'"));
}

// ---- Deeper: a remote frame several local same-origin documents down ----

/// An iframe element showing `doc` with the given CSS.
fn local_frame(css: &str, doc: &str) -> String {
    format!(r#"<iframe style="{css}" srcdoc="{}"></iframe>"#, doc.replace('&', "&amp;").replace('"', "&quot;"))
}

const BARE: &str = "<style>*{margin:0;border:0}iframe{display:block;width:200px;height:100px}</style>";
const REMOTE: &str = "<iframe src='https://child.test/a'></iframe>";

/// The owner embeds `levels` nested same-origin documents. `around` gives, per
/// level from the outermost, what precedes and follows the next frame inside
/// it; the innermost level holds the remote frame.
fn deep_body(around: &[(&str, &str)], owner_extra: &str) -> String {
    let mut inner = REMOTE.to_owned();
    for (level, (before, after)) in around.iter().enumerate().rev() {
        let size = (300 - 20 * level as i32, 160 - 10 * level as i32);
        inner = local_frame(&format!("width:{}px;height:{}px", size.0, size.1), &format!("{BARE}{before}{inner}{after}"));
    }
    format!("{inner}{owner_extra}")
}

fn deep_page(dpr: f32, around: &[(&str, &str)], owner_extra: &str) -> (Engine, Page) {
    let (mut owner, _) = isolated(OWNER);
    owner.set_device_pixel_ratio(dpr);
    let mut page = owner.load_html(&format!("<style>{MATTE_CSS}</style>{}", deep_body(around, owner_extra)), url(OWNER), VIEW);
    wait(&owner, &mut page, |p| !p.remote_frames().is_empty());
    settle(&owner, &mut page);
    (owner, page)
}

fn inner_dim() -> String { "<div style='position:absolute;left:0;top:0;width:300px;height:160px;background:rgba(0,0,0,.2);pointer-events:none'></div>".into() }

#[test]
fn an_owner_dimmer_composes_a_remote_frame_at_every_depth_of_local_children() {
    for levels in [2, 3] {
        let around = vec![("", ""); levels];
        let (_owner, mut page) = deep_page(1.0, &around, DIM);
        let found = mattes(&mut page, 1., (0., 0.), 420, 260);
        assert_eq!(found.len(), 1, "{levels} levels: {:?}", page.remote_frame_layers());
        let (k, t) = matte_at(&found[0], 100, 50);
        assert!(k.iter().all(|&v| v <= 1) && t.iter().all(|&v| near(v, 204, 2)), "{levels}: {k:?} {t:?}");
        assert_matte_matches_paint(&page, &found[0], 1., (0., 0.), 420, 260);
    }
}

#[test]
fn dimmers_at_every_depth_multiply_and_line_up_at_device_scales() {
    let dim = inner_dim();
    let around = [("", dim.as_str()), ("<div style='height:11px'></div>", dim.as_str()), ("<p style='margin:0 0 0 13px;height:7px'></p>", "")];
    for dpr in [1.0f32, 1.5, 2.0, 2.625] {
        let (_owner, mut page) = deep_page(dpr, &around, DIM);
        let (w, h) = ((420. * dpr) as u32, (260. * dpr) as u32);
        let found = mattes(&mut page, dpr, (0., 0.), w, h);
        assert_eq!(found.len(), 1, "dpr {dpr}");
        let (k, t) = matte_at(&found[0], (50. * dpr) as i32, (40. * dpr) as i32);
        // .8 three times.
        assert!(k.iter().all(|&v| v <= 3) && t.iter().all(|&v| near(v, 131, 4)), "dpr {dpr}: {k:?} {t:?}");
        // Each document's picture has one alpha for its three channels, taken
        // from the green one. On an edge between two pixels the rounding of three
        // pictures adds up, by the marker's color, which is another in each run:
        // 3 is the most for every pair of a green and another channel there is.
        assert_matte_matches_paint_within(3, &page, &found[0], dpr, (0., 0.), w, h);
        assert_eq!(found, page.remote_frame_mattes_raster(dpr, (0., 0.), (w, h)), "dpr {dpr}");
    }
}

#[test]
fn a_dimmer_in_the_middle_level_alone_composes_the_frame_below_it() {
    let dim = inner_dim();
    let (_owner, mut page) = deep_page(1.0, &[("", ""), ("", dim.as_str()), ("", "")], "");
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1, "{:?}", page.remote_frame_layers());
    let (k, t) = matte_at(&found[0], 100, 50);
    assert!(k.iter().all(|&v| v <= 1) && t.iter().all(|&v| near(v, 204, 2)), "{k:?} {t:?}");
    assert_matte_matches_paint(&page, &found[0], 1., (0., 0.), 420, 260);
}

#[test]
fn clickable_layers_at_every_depth_occlude_the_frame() {
    let at = |x: i32| format!("<div style='position:absolute;left:{x}px;top:10px;width:20px;height:30px'></div>");
    let (one, two, three) = (at(10), at(50), at(90));
    let owner_extra = at(130);
    let (_owner, mut page) = deep_page(1.0, &[("", one.as_str()), ("", two.as_str()), ("", three.as_str())], &owner_extra);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1, "{:?}", page.remote_frame_layers());
    let mut occluders = found[0].occluders.clone();
    occluders.sort_unstable();
    assert_eq!(occluders, [10, 50, 90, 130].map(|x| (x, 10, 20, 30)));
}

#[test]
fn a_scroll_two_documents_down_moves_the_matte_with_the_frame() {
    let around = [("", ""), ("<div style='height:40px'></div>", "<div style='height:900px'></div>")];
    let (owner, mut page) = deep_page(1.0, &around, DIM);
    let before = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(before.len(), 1);
    assert_eq!(page.remote_frame_layers()[0].rect.y, 40.0);
    check(&owner, &mut page, "frames[0].frames[0].scrollTo(0,15); true");
    settle(&owner, &mut page);
    assert_eq!(page.remote_frame_layers()[0].rect.y, 25.0);
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found.len(), 1);
    assert_matte_matches_paint(&page, &found[0], 1., (0., 0.), 420, 260);
    assert_eq!(found, page.remote_frame_mattes_raster(1., (0., 0.), (420, 260)));
}

#[test]
fn a_deep_frame_nothing_alters_needs_no_matte_and_a_page_without_one_rasters_nothing() {
    let (_owner, mut page) = deep_page(1.0, &[("", ""), ("", "")], "");
    assert!(mattes(&mut page, 1., (0., 0.), 420, 260).is_empty());
    // Local children several deep without any remote frame.
    let (mut owner, _) = isolated(OWNER);
    let body = format!("{}{DIM}", local_frame("width:300px;height:160px", &local_frame("width:200px;height:100px", "text")));
    let mut page = owner.load_html(&body, url(OWNER), VIEW);
    settle(&owner, &mut page);
    assert!(mattes(&mut page, 1., (0., 0.), 420, 260).is_empty());
    assert_eq!((page.matte_rasters(), page.nested_stand_in_stats()), (0, (0, 0)));
}

// ---- Transforms above a remote frame inside local same-origin documents ----

type Map = [f32; 6];

fn about(centre: (f32, f32), linear: [f32; 4]) -> Map {
    let [a, b, c, d] = linear;
    let (x, y) = centre;
    [a, b, c, d, x - a * x - c * y, y - b * x - d * y]
}

fn turn(degrees: f32, by: f32) -> [f32; 4] {
    let (s, c) = degrees.to_radians().sin_cos();
    [c * by, s * by, -s * by, c * by]
}

fn then(outer: Map, inner: Map) -> Map { rabbithole_engine::style::multiply_matrix(outer, inner) }

fn shift(x: f32, y: f32) -> Map { [1.0, 0.0, 0.0, 1.0, x, y] }

fn at(m: Map, x: f32, y: f32) -> (f32, f32) { (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]) }

/// The one matte of `page` places the frame's box by `forward` (frame CSS px
/// to viewport CSS px) and matches what the page paints.
#[track_caller]
fn assert_placed(page: &mut Page, forward: Map, dpr: f32, what: &str) {
    let (w, h) = ((420. * dpr) as u32, (260. * dpr) as u32);
    let layer = page.remote_frame_layers().remove(0);
    assert!(!layer.clip.is_empty() && layer.warped, "{what}: {layer:?}");
    let corner = at(forward, 0., 0.);
    assert!((layer.rect.x - corner.0).abs() < 0.05 && (layer.rect.y - corner.1).abs() < 0.05, "{what}: corner at {:?}, not {corner:?}", layer.rect);
    let found = mattes(page, dpr, (0., 0.), w, h);
    assert_eq!(found.len(), 1, "{what}");
    let m = &found[0];
    let a = m.xform.unwrap_or_else(|| panic!("{what}: no map"));
    let (ox, oy) = placement(page, m.id, dpr, (0., 0.));
    for (cx, cy) in [(10., 10.), (100., 50.), (190., 90.), (20., 80.), (180., 15.)] {
        let (vx, vy) = at(forward, cx, cy);
        let got = at(a, vx * dpr - ox as f32, vy * dpr - oy as f32);
        assert!((got.0 - cx * dpr).abs() < 0.6 && (got.1 - cy * dpr).abs() < 0.6, "{what} dpr {dpr}: ({cx},{cy}) -> {got:?}");
    }
    // Interior and empty pixels are exact; only the resampled edges may differ.
    let cv = composed(page, dpr, (0., 0.), w, h);
    let marker = remote_frame_color(m.id);
    let (mut solid, mut interior_bad, mut edge, mut edge_bad) = (0, 0, 0, 0);
    for j in 0..m.height as i32 {
        for i in 0..m.width as i32 {
            let (x, y) = (ox + m.offset.0 + i, oy + m.offset.1 + j);
            let d = cv.data[y as usize * w as usize + x as usize];
            let (k, t) = matte_at(m, x - ox, y - oy);
            let partial = t[0] > 0 && !(k == [0; 3] && t[0] >= 250) && {
                // Within a pixel of the frame's box edge.
                let p = at(a, (x - ox) as f32 + 0.5, (y - oy) as f32 + 0.5);
                p.0 < 2.0 * dpr || p.1 < 2.0 * dpr || p.0 > 198.0 * dpr || p.1 > 98.0 * dpr
            };
            let off = (0..3).any(|c| { let s = [16u32, 8, 0][c]; !near((d >> s) & 255, (k[c] + (t[c] * ((marker >> s) & 255) + 127) / 255).min(255), if partial { 12 } else { 3 }) });
            if t[0] == 0 { continue; }
            if partial { edge += 1; edge_bad += off as u32; } else { solid += 1; interior_bad += off as u32; }
        }
    }
    assert!(solid > 1000, "{what}: {solid} solid pixels");
    assert_eq!(interior_bad, 0, "{what} dpr {dpr}: of {solid}");
    assert!(edge_bad * 20 <= edge.max(20), "{what} dpr {dpr}: {edge_bad} of {edge} edge pixels differ");
}

/// A local child 260x160 at (60, 40) with `css`, its document `inner` holding
/// the remote frame (200x100) at (30, 20).
fn turned_page(dpr: f32, css: &str, inner: &str, owner_extra: &str) -> (Engine, Page) {
    let (mut owner, _) = isolated(OWNER);
    owner.set_device_pixel_ratio(dpr);
    let doc = format!("{BARE}<div style='position:absolute;left:30px;top:20px'>{inner}</div>");
    let body = format!("<style>{MATTE_CSS}</style><div style='position:absolute;left:60px;top:40px'>{}</div>{owner_extra}", local_frame(&format!("width:260px;height:160px;{css}"), &doc));
    let mut page = owner.load_html(&body, url(OWNER), VIEW);
    wait(&owner, &mut page, |p| !p.remote_frames().is_empty());
    settle(&owner, &mut page);
    (owner, page)
}

/// Where `linear` about the local child's centre draws its viewport.
fn child_at(linear: [f32; 4]) -> Map { then(about((190., 120.), linear), shift(60., 40.)) }

#[test]
fn a_transformed_local_child_composes_its_remote_frame() {
    let cases: [(&str, [f32; 4]); 4] = [
        ("transform:rotate(10deg)", turn(10., 1.)),
        ("transform:rotate(90deg)", turn(90., 1.)),
        ("transform:scale(.6)", turn(0., 0.6)),
        ("transform:skewX(20deg)", [1., 0., 20f32.to_radians().tan(), 1.]),
    ];
    for (css, linear) in cases {
        for dpr in [1.0, 1.5, 2.0] {
            for owner_extra in ["", DIM] {
                let (_owner, mut page) = turned_page(dpr, css, REMOTE, owner_extra);
                assert_placed(&mut page, then(child_at(linear), shift(30., 20.)), dpr, css);
            }
        }
    }
}

#[test]
fn a_transformed_frame_inside_a_local_child_composes_with_or_without_one_around_it() {
    let inner = "<iframe src='https://child.test/a' style='transform:rotate(-15deg) scale(.7)'></iframe>";
    let own = then(shift(30., 20.), about((100., 50.), turn(-15., 0.7)));
    for dpr in [1.0, 2.0] {
        let (_owner, mut page) = turned_page(dpr, "", inner, "");
        assert_placed(&mut page, then(shift(60., 40.), own), dpr, "inner only");
        let (_owner, mut page) = turned_page(dpr, "transform:rotate(25deg) scale(.9)", inner, DIM);
        assert_placed(&mut page, then(child_at(turn(25., 0.9)), own), dpr, "both");
    }
}

#[test]
fn transforms_two_local_documents_up_compose_and_keep_occluders() {
    let (mut owner, _) = isolated(OWNER);
    let click = "<div style='position:absolute;left:100px;top:40px;width:20px;height:20px'></div>";
    let middle = format!("{BARE}{}{click}", local_frame("display:block;margin:20px 0 0 30px;width:200px;height:100px;transform:scale(.8)", &format!("{BARE}{REMOTE}")));
    let body = format!("<style>{MATTE_CSS}</style><div style='position:absolute;left:60px;top:40px'>{}</div>", local_frame("width:260px;height:160px;transform:rotate(12deg)", &middle));
    let mut page = owner.load_html(&body, url(OWNER), VIEW);
    wait(&owner, &mut page, |p| !p.remote_frames().is_empty());
    settle(&owner, &mut page);
    let forward = then(child_at(turn(12., 1.)), then(shift(30., 20.), about((100., 50.), turn(0., 0.8))));
    assert_placed(&mut page, forward, 1., "two up");
    let found = mattes(&mut page, 1., (0., 0.), 420, 260);
    assert_eq!(found[0].occluders.len(), 1, "{:?}", found[0].occluders);
    // The clickable box, turned with the outer child: around (170, 90) of its viewport.
    let (ox, oy) = placement(&page, found[0].id, 1., (0., 0.));
    let (x, y) = at(child_at(turn(12., 1.)), 110., 50.);
    let (x, y) = (x as i32 - ox - found[0].offset.0, y as i32 - oy - found[0].offset.1);
    let (a, b, w, h) = found[0].occluders[0];
    assert!(x >= a && y >= b && x < a + w as i32 && y < b + h as i32, "({x}, {y}) in {:?}", found[0].occluders);
}

#[test]
fn a_three_dimensional_or_flat_local_child_keeps_its_frames_hidden() {
    for css in ["transform:scale(0)", "transform:perspective(400px) rotateY(40deg)"] {
        let (_owner, mut page) = turned_page(1.0, css, REMOTE, "");
        assert!(page.remote_frame_layers().iter().all(|l| l.clip.is_empty()), "{css}");
        assert!(mattes(&mut page, 1., (0., 0.), 420, 260).is_empty(), "{css}");
    }
}

#[test]
fn a_clicked_link_naming_a_frame_of_another_process_navigates_that_frame() {
    let (mut engine, _) = isolated(OWNER);
    let mut page = engine.load_html(r#"
        <style>*{margin:0;border:0}a,iframe{display:block;width:100px;height:40px}</style>
        <a href="https://child.test/next" target=f>x</a>
        <iframe name=f src="https://child.test/first"></iframe>"#, url(OWNER), VIEW);
    let before = first(&engine, &mut page);
    engine.pointer_down(&mut page, 10., 10., 0, Default::default());
    let up = engine.pointer_up(&mut page, 10., 10., 0, Default::default());
    assert!(!matches!(up.action, rabbithole_engine::ClickAction::Navigate { .. }) && up.outcome.navigation.is_none(), "{up:?}");
    wait(&engine, &mut page, |p| p.remote_frames().iter().any(|f| f.navigation != before.navigation));
    let after = page.remote_frames().remove(0);
    assert_eq!((after.id, after.request.url.to_string()), (before.id, format!("{CHILD}/next")));
    assert_eq!(after.request.referer.as_ref().map(ToString::to_string), Some(format!("{OWNER}/")));
}

#[test]
fn a_local_frames_link_reaches_a_sibling_of_another_process() {
    let (mut engine, _) = isolated(OWNER);
    let mut page = engine.load_html(r#"
        <style>*{margin:0;border:0}iframe{display:block;width:100px;height:40px}</style>
        <iframe srcdoc='<body style="margin:0"><a href="https://child.test/next" target=f style="display:block;height:40px">x</a>'></iframe>
        <iframe name=f src="https://child.test/first"></iframe>"#, url(OWNER), VIEW);
    let before = first(&engine, &mut page);
    wait(&engine, &mut page, |p| !p.frames_loading() || !p.frame_pages().is_empty());
    for _ in 0..20 { engine.tick(&mut page); std::thread::sleep(Duration::from_millis(5)); }
    engine.pointer_down(&mut page, 10., 10., 0, Default::default());
    engine.pointer_up(&mut page, 10., 10., 0, Default::default());
    wait(&engine, &mut page, |p| p.remote_frames().iter().any(|f| f.navigation != before.navigation));
    let after = page.remote_frames().remove(0);
    assert_eq!((after.id, after.request.url.to_string()), (before.id, format!("{CHILD}/next")));
}

/// The frames above this process's document may be sandboxed without it
/// knowing, so nothing below it is looked up through them.
#[test]
fn a_frame_under_a_parent_in_another_process_does_not_reach_its_sibling() {
    let (mut engine, broker) = isolated(CHILD);
    engine.set_remote_parent(vec![OWNER.into()], false, false);
    engine.allow_remote_popups();
    let mut page = engine.load_html(r#"
        <style>*{margin:0;border:0}iframe{display:block;width:100px;height:40px}</style>
        <iframe srcdoc='<body style="margin:0"><a href="/next" target=f style="display:block;height:40px">x</a>'></iframe>
        <iframe name=f srcdoc="y"></iframe>"#, url(CHILD), VIEW);
    for _ in 0..40 { engine.tick(&mut page); engine.flush_display_list(&mut page); std::thread::sleep(Duration::from_millis(5)); }
    engine.pointer_down(&mut page, 10., 10., 0, Default::default());
    let up = engine.pointer_up(&mut page, 10., 10., 0, Default::default());
    assert_eq!(up.outcome.new_windows.iter().map(|r| r.url.to_string()).collect::<Vec<_>>(), [format!("{CHILD}/next")]);
    for _ in 0..20 { engine.tick(&mut page); std::thread::sleep(Duration::from_millis(5)); }
    assert!(broker.requests.lock().unwrap().is_empty(), "{:?}", broker.requests.lock().unwrap());
}

/// A frame in a process of its own has nothing there to navigate the frames
/// above it with, however it asks.
#[test]
fn a_frame_under_a_parent_in_another_process_does_not_navigate_above_itself() {
    for target in ["_top", "_parent"] {
        let (mut engine, broker) = isolated(CHILD);
        engine.set_remote_parent(vec![OWNER.into()], false, false);
        engine.allow_remote_popups();
        let html = format!(r#"<a href=/a target={target}>x</a><form action=/b target={target}></form><form action=/c><button formtarget={target}></button></form>
            <script>setTimeout(() => {{ document.links[0].click(); window.open('/d', '{target}'); document.forms[0].submit();
                document.forms[1].requestSubmit(document.querySelector('button')); try {{ {p}.location.href = '/e' }} catch (e) {{}} }}, 0)</script>"#,
            p = &target[1..]);
        let mut page = engine.load_html(&html, url(CHILD), VIEW);
        for _ in 0..40 {
            let out = engine.tick(&mut page);
            assert!(out.navigation.is_none() && out.new_windows.is_empty(), "{target}");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(broker.requests.lock().unwrap().is_empty(), "{target}: {:?}", broker.requests.lock().unwrap());
    }
}

/// The sandbox on the frame's element, in the other process, also holds for
/// the frames inside it.
#[test]
fn a_frame_below_a_sandboxed_root_does_not_navigate_the_root() {
    let (mut engine, _) = isolated(CHILD);
    engine.set_remote_parent(vec![OWNER.into()], false, false);
    let mut page = engine.load_html(r#"<iframe srcdoc="<a href='https://child.test/next' target=_parent>x</a><script>setTimeout(() => { document.links[0].click(); parent.location.href = 'https://child.test/other' }, 0)</script>"></iframe>"#, url(CHILD), VIEW);
    for _ in 0..40 {
        let out = engine.tick(&mut page);
        assert!(out.navigation.is_none(), "{:?}", out.navigation.map(|n| n.request.url.to_string()));
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The pieces of what is under a frame, put together.
struct Whole { offset: (i32, i32), width: u32, height: u32, pixels: Vec<u32> }

fn whole(u: &RemoteUnder) -> Whole {
    let left = u.pieces.iter().map(|p| p.offset.0).min().unwrap();
    let top = u.pieces.iter().map(|p| p.offset.1).min().unwrap();
    let width = (u.pieces.iter().map(|p| p.offset.0 + p.width as i32).max().unwrap() - left) as u32;
    let height = (u.pieces.iter().map(|p| p.offset.1 + p.height as i32).max().unwrap() - top) as u32;
    let mut pixels = vec![0; (width * height) as usize];
    let mut filled = 0;
    for p in &u.pieces {
        assert_eq!(p.pixels.len(), (p.width * p.height) as usize);
        for y in 0..p.height { for x in 0..p.width {
            let at = ((p.offset.1 - top) as u32 + y) * width + (p.offset.0 - left) as u32 + x;
            pixels[at as usize] = p.pixels[(y * p.width + x) as usize];
            filled += 1;
        } }
    }
    assert_eq!(filled, pixels.len(), "the pieces cover their box once");
    Whole { offset: (left, top), width, height, pixels }
}

/// A frame that paints nothing shows what the page without the frame shows:
/// what is under it, through everything the page puts above it.
fn assert_unders_restore_the_page(body: &str, scale: f32, scrolls: &[f32]) {
    use rabbithole_engine::layout::paint::LayerMotion;
    use rabbithole_engine::{UnderItems, UnderRun};
    let view = Viewport { width: 420., height: 260. };
    let (w, h) = ((view.width * scale) as u32, (view.height * scale) as u32);
    let (owner, mut page, frame) = matte_page(view, body);
    let (mut bare_owner, _) = isolated(OWNER);
    let bare_html = format!("<style>{MATTE_CSS} iframe{{visibility:hidden}}</style>{body}");
    let mut bare = bare_owner.load_html(&bare_html, url(OWNER), view);
    for &scroll in scrolls {
        for (engine, page) in [(&owner, &mut page), (&bare_owner, &mut bare)] {
            engine.set_page_scroll(page, 0., scroll);
            engine.flush_display_list(page);
            engine.present(page);
        }
        let runs = [UnderRun { items: UnderItems::Range(0..page.display_list.items.len()), layer: 0, motion: LayerMotion::Scroll }];
        let canvas = UnderCanvas { scale, scroll: (0., scroll), origin: (0., scroll), size: (w, h), viewport: (w, h), fill: page.background };
        let unders = page.remote_frame_unders(canvas, &runs);
        assert_eq!(unders.len(), 1, "scroll {scroll}: {body}");
        assert_eq!((unders[0].id, unders[0].layer), (frame.id, 0));
        let u = whole(&unders[0]);
        let matte = mattes(&mut page, scale, (0., scroll), w, h).into_iter().next();
        let (want, now) = (composed(&bare, scale, (0., scroll), w, h), composed(&page, scale, (0., scroll), w, h));
        let (ox, oy) = placement(&page, frame.id, scale, (0., scroll));
        let marker = remote_frame_color(frame.id);
        let (mut seen, mut through) = (0, 0);
        for j in 0..u.height as i32 {
            for i in 0..u.width as i32 {
                let (x, y) = (u.offset.0 + i, u.offset.1 + j);
                if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 { continue; }
                let at = (y * w as i32 + x) as usize;
                let under = u.pixels[(j * u.width as i32 + i) as usize];
                assert_eq!(under >> 24, 255);
                let (k, t) = match &matte {
                    Some(m) if x - ox >= m.offset.0 && y - oy >= m.offset.1 && x - ox < m.offset.0 + m.width as i32 && y - oy < m.offset.1 + m.height as i32 => matte_at(m, x - ox, y - oy),
                    _ if now.data[at] & 0xff_ffff == marker => ([0; 3], [255; 3]),
                    _ => continue,
                };
                through += u32::from(t != [255; 3] && t != [0; 3]);
                for (c, s) in [16u32, 8, 0].into_iter().enumerate() {
                    let got = (k[c] + (t[c] * ((under >> s) & 255) + 127) / 255).min(255);
                    assert!(near(got, (want.data[at] >> s) & 255, 3), "({x},{y}) channel {c}: {got} for {}, K {} T {} at scroll {scroll}: {body}", (want.data[at] >> s) & 255, k[c], t[c]);
                }
                seen += 1;
            }
        }
        assert!(seen > 0, "{body}");
        assert!(matte.is_none() || through > 0 || !body.contains("rgba"), "{body}");
        // Nothing changed: nothing is painted again.
        let rasters = page.under_rasters();
        assert_eq!(page.remote_frame_unders(canvas, &runs), unders);
        assert_eq!(page.under_rasters(), rasters);
    }
}

#[test]
fn what_is_under_a_frame_restores_the_page_without_it() {
    const F: &str = r#"<iframe src="https://child.test/a"></iframe>"#;
    let page = "<style>body{background:linear-gradient(#fd8,#8df);height:900px}p{font:20px sans-serif;position:absolute;left:10px;top:20px}</style><p>Words under the frame, on more than one line of text.</p>";
    for body in [
        format!("{page}<div style='position:relative'>{F}</div>"),
        // In front of it, half covering it.
        format!("{page}<div style='position:relative'>{F}</div><div style='position:absolute;left:0;top:30px;width:300px;height:40px;background:rgba(0,40,0,.5)'></div>"),
        // Groups, a rounded clip and a mask apply to the frame and leave what is under it.
        format!("{page}<div style='position:relative;opacity:.4'><p>In the group</p>{F}</div>"),
        format!("{page}<div style='position:relative;width:200px;height:100px;border-radius:30px;overflow:hidden;background:#cfc'>{F}</div>"),
        format!("{page}<div style='position:relative;width:200px;-webkit-mask-image:linear-gradient(#000,transparent);mask-image:linear-gradient(#000,transparent)'>{F}</div>"),
        format!("{page}<div style='position:absolute;left:33.3px;top:41.7px'>{F}</div>"),
    ] {
        for scale in [1., 2.625] { assert_unders_restore_the_page(&body, scale, &[0., 25.5]); }
    }
}

#[test]
fn a_frame_under_a_blend_mode_a_filter_or_a_rotation_has_no_answer() {
    use rabbithole_engine::layout::paint::LayerMotion;
    use rabbithole_engine::{UnderItems, UnderRun};
    for style in ["mix-blend-mode:multiply", "filter:blur(2px)", "transform:rotate(9deg)"] {
        let (_owner, mut page, _) = matte_page(VIEW, &format!(r#"<div style="{style}"><iframe src="https://child.test/a"></iframe></div>"#));
        let runs = [UnderRun { items: UnderItems::Range(0..page.display_list.items.len()), layer: 0, motion: LayerMotion::Scroll }];
        let canvas = UnderCanvas { scale: 1., scroll: (0., 0.), origin: (0., 0.), size: (420, 260), viewport: (420, 260), fill: page.background };
        assert_eq!(page.remote_frame_unders(canvas, &runs), [], "{style}");
    }
}

/// What is under the frames of `page`, all of it in one layer.
fn unders_of(page: &mut Page, size: (u32, u32), origin: f32, scroll: f32) -> Vec<RemoteUnder> {
    use rabbithole_engine::layout::paint::LayerMotion;
    use rabbithole_engine::{UnderItems, UnderRun};
    let runs = [UnderRun { items: UnderItems::Range(0..page.display_list.items.len()), layer: 0, motion: LayerMotion::Scroll }];
    let canvas = UnderCanvas { scale: 1., scroll: (0., scroll), origin: (0., origin), size, viewport: (size.0, 260), fill: page.background };
    page.remote_frame_unders(canvas, &runs)
}

#[test]
fn only_what_changes_under_a_frame_is_painted_again() {
    let (engine, mut page, _) = matte_page(VIEW, r#"<style>body{margin:0;height:3000px}iframe{position:absolute;left:0;top:0;width:400px;height:600px;border:0}div{position:absolute;width:20px;height:20px;background:#f00}</style>
        <div id=far style="left:0;top:2000px"></div><div id=near style="left:300px;top:10px"></div><iframe src="https://child.test/a"></iframe>"#);
    let size = (420, 700);
    let set = |page: &mut Page, js: &str| { engine.eval_in_page(page, js); engine.flush_display_list(page); };
    let first = unders_of(&mut page, size, 0., 0.);
    // 400 x 600 and the margin: two columns, three rows.
    assert_eq!((first[0].pieces.len(), page.under_rasters()), (6, 6));
    set(&mut page, "document.getElementById('far').style.background='#00f'");
    assert_eq!(unders_of(&mut page, size, 0., 0.), first, "a change elsewhere on the page");
    // The canvas moves: the same pieces, at other places in it.
    let moved = unders_of(&mut page, size, 40., 60.);
    assert_eq!(page.under_rasters(), 6);
    assert!(moved[0].pieces.iter().zip(&first[0].pieces).all(|(a, b)| a.stamp == b.stamp && a.offset == (b.offset.0, b.offset.1 - 40)));
    set(&mut page, "document.getElementById('near').style.background='#00f'");
    let after = unders_of(&mut page, size, 0., 0.);
    assert_eq!(page.under_rasters(), 7, "one piece");
    let (w, before) = (whole(&after[0]), whole(&first[0]));
    let at = |w: &Whole, x: i32, y: i32| w.pixels[((y - w.offset.1) as u32 * w.width + (x - w.offset.0) as u32) as usize];
    assert_eq!((at(&before, 310, 20), at(&w, 310, 20)), (0xffff_0000, 0xff00_00ff));
}

/// A frame larger than the limits, on a page no two neighbour pixels of which are alike.
#[test]
fn what_is_told_of_a_large_frame_has_a_limit() {
    use rabbithole_engine::{MAX_UNDER_BYTES, MAX_UNDER_PIECES};
    let page = |background: &str| matte_page(Viewport { width: 3840., height: 2000. }, &format!(r#"<style>body{{margin:0;height:9000px;background:{background}}}iframe{{position:absolute;left:0;top:0;width:3840px;height:6000px;border:0}}</style><iframe src="https://child.test/a"></iframe>"#));
    let size = (3840, 5000);
    let bytes = |u: &RemoteUnder| u.pieces.iter().map(|p| p.pixels.wire_bytes()).sum::<usize>();
    let (_plain_owner, mut plain, _) = page("#fff");
    let all = unders_of(&mut plain, size, 0., 2000.);
    assert_eq!(all[0].pieces.len(), 16 * 20, "all of what the canvas shows");
    assert!(bytes(&all[0]) < 10_000);
    let (_noisy_owner, mut noisy, _) = page("repeating-linear-gradient(90deg,#000 0 1px,#fff 1px 2px)");
    let some = unders_of(&mut noisy, size, 0., 2000.);
    assert!(bytes(&some[0]) <= MAX_UNDER_BYTES && bytes(&some[0]) > MAX_UNDER_BYTES / 2 && some[0].pieces.len() <= MAX_UNDER_PIECES);
    // What is near the viewport (from 2000 to 2260 here) is there.
    for x in (0..3840).step_by(256) {
        for y in [2000, 2130, 2259] {
            assert!(some[0].pieces.iter().any(|p| (p.offset.0..p.offset.0 + p.width as i32).contains(&x) && (p.offset.1..p.offset.1 + p.height as i32).contains(&y)), "({x},{y})");
        }
    }
}

/// A page puts what its frame needs on the frame's window as soon as it has
/// inserted it: the document stays when it is the one `src` asks for.
#[test]
fn a_blank_frame_keeps_its_window_until_its_src_changes() {
    let (mut engine, _) = isolated(OWNER);
    let mut page = engine.load_html("<body></body>", url(OWNER), VIEW);
    let ticks = |page: &mut Page| for _ in 0..40 {
        engine.tick(page);
        std::thread::sleep(Duration::from_millis(2));
    };
    check(&engine, &mut page, r#"window.loads = [0, 0, 0]; window.f = ['', 'about:blank', 'javascript:void(0)'].map((src, i) => {
        const f = document.createElement('iframe');
        if (src) f.src = src;
        f.onload = () => loads[i]++;
        document.body.appendChild(f);
        f.contentWindow.mark = f.mark = {};
        return f;
    }); true"#);
    ticks(&mut page);
    check(&engine, &mut page, "f.every(f => f.contentWindow.mark === f.mark)");
    check(&engine, &mut page, "loads.join() === '1,1,1'");
    engine.eval_in_page(&mut page, "f[1].src = 'about:blank'");
    ticks(&mut page);
    check(&engine, &mut page, "f[1].contentWindow.mark === undefined && loads[1] === 2");
}

/// What a frame of another process holds is not known here: it is hidden
/// only when the user says so.
#[test]
fn an_overlay_with_a_remote_frame_in_it_waits_for_the_user() {
    use rabbithole_engine::overlays::{Left, Removed};
    let (mut engine, _) = isolated(OWNER);
    let text = "<p>What the people of the forum wrote about it today, in a line or two.</p>".repeat(20);
    let page = |frame: &str| format!("<main>{text}</main><div style='position:fixed;inset:0;background:#fff'><p>Go on in the app</p>{frame}</div>");
    let mut asked = engine.load_html(&page(&format!("<iframe src='{CHILD}/x' style='width:200px;height:100px'></iframe>")), url(OWNER), VIEW);
    first(&engine, &mut asked);
    assert_eq!(engine.remove_overlays(&mut asked, false), Removed { left: Some(Left::Frame), ..Default::default() });
    assert_eq!(engine.remove_overlays(&mut asked, true).hidden, 1);
    // Nor is what such a frame lies on.
    let mut under = engine.load_html(&format!("{}<iframe src='{CHILD}/x' style='position:fixed;left:100px;top:80px;width:200px;height:100px;z-index:9'></iframe>", page("<button>Open the app</button>")), url(OWNER), VIEW);
    first(&engine, &mut under);
    assert_eq!(engine.remove_overlays(&mut under, false), Removed { left: Some(Left::Frame), ..Default::default() });
    // Nor what has a frame of this process with such a frame in it.
    let inner = format!("<iframe srcdoc=\"<iframe src='{CHILD}/x' style='width:200px;height:100px'></iframe>\" style='width:300px;height:150px'></iframe>");
    let mut nested = engine.load_html(&page(&inner), url(OWNER), VIEW);
    wait(&engine, &mut nested, |p| p.frames.children.iter().any(|c| c.page.as_ref().is_some_and(|p| p.doc.find_element("iframe").is_some())));
    assert_eq!(engine.remove_overlays(&mut nested, false), Removed { left: Some(Left::Frame), ..Default::default() });
    // One that pays is not hidden either way, and one that nobody sees says nothing.
    let mut pays = engine.load_html(&page(&format!("<iframe src='{CHILD}/x' allow='payment' style='width:200px;height:100px'></iframe>")), url(OWNER), VIEW);
    first(&engine, &mut pays);
    assert_eq!(engine.remove_overlays(&mut pays, true), Removed { left: Some(Left::SignIn), ..Default::default() });
    let mut tiny = engine.load_html(&page(&format!("<iframe src='{CHILD}/x' style='width:1px;height:1px'></iframe>")), url(OWNER), VIEW);
    assert_eq!(engine.remove_overlays(&mut tiny, false).hidden, 1);
}

/// An advertisement can carry its whole document in the name of its frame.
#[test]
fn remote_frames_hand_over_a_long_name_once_and_whole() {
    for len in [4096, 4097, 20_000, 200_000, MAX_REMOTE_NAME] {
        let (mut owner, _) = isolated(OWNER);
        let mut page = owner.load_html(&format!(r#"<iframe name="{}" src="https://child.test/a"></iframe>"#, "x".repeat(len)), url(OWNER), VIEW);
        let sent = first(&owner, &mut page);
        assert_eq!(sent.name.len(), len);
        assert!(page.release_remote_request(sent.id, sent.navigation));
        check(&owner, &mut page, "document.querySelector('iframe').style.width='350px';true");
        wait(&owner, &mut page, |p| p.remote_frames().iter().any(|f| f.rect.w == 350.));
        assert!(page.remote_frames()[0].name.is_empty(), "a new size does not repeat the name");
        assert!(page.take_console().is_empty());
    }
}

#[test]
fn a_frame_with_a_name_over_the_limit_loads_without_it_and_says_so() {
    let (mut owner, _) = isolated(OWNER);
    let html = format!(r#"<iframe name="{}" src="https://child.test/a?secret"></iframe>"#, "x".repeat(MAX_REMOTE_NAME + 1));
    let mut page = owner.load_html(&html, url(OWNER), VIEW);
    let sent = first(&owner, &mut page);
    assert!(sent.name.is_empty());
    assert_eq!(sent.request.url.path, "/a");
    let lines = page.take_console();
    assert!(lines.iter().any(|(level, line)| level == "warn" && line.contains("https://child.test starts without its name") && !line.contains("secret")), "{lines:?}");
}

#[test]
fn a_changed_name_goes_with_the_next_navigation_of_the_frame() {
    let (mut owner, _) = isolated(OWNER);
    let mut page = owner.load_html(r#"<iframe name="one" src="https://child.test/a"></iframe>"#, url(OWNER), VIEW);
    let sent = first(&owner, &mut page);
    assert_eq!(sent.name, "one");
    assert!(page.release_remote_request(sent.id, sent.navigation));
    check(&owner, &mut page, "document.querySelector('iframe').name='two';true");
    let same = page.remote_frames().remove(0);
    assert_eq!((same.navigation, same.placement_only), (sent.navigation, true), "the document that runs is not replaced");
    check(&owner, &mut page, "document.querySelector('iframe').src='https://child.test/b';true");
    wait(&owner, &mut page, |p| p.remote_frames().iter().any(|f| f.navigation != sent.navigation));
    assert_eq!(page.remote_frames()[0].name, "two");
}

#[test]
fn without_isolation_a_frame_gets_a_name_of_any_length() {
    let mut engine = Engine::new_bundled_fonts_only();
    let html = format!(r#"<iframe name="{}" srcdoc="<script>parent.seen=window.name.length</script>"></iframe>"#, "x".repeat(MAX_REMOTE_NAME + 1));
    let mut page = engine.load_html(&html, url(OWNER), VIEW);
    wait(&engine, &mut page, |p| !p.frames_loading());
    check(&engine, &mut page, &format!("window.seen==={}", MAX_REMOTE_NAME + 1));
}

/// `window.name` outlives the document, also without another process.
#[test]
fn a_local_frame_keeps_the_name_its_document_left() {
    let mut engine = Engine::new_bundled_fonts_only();
    let mut page = engine.load_html(r#"<iframe name=first srcdoc="<script>parent.seen=[name];name='own'</script>"></iframe>"#, url(OWNER), VIEW);
    wait(&engine, &mut page, |p| !p.frames_loading());
    let next = |name: &str| format!("var f=document.querySelector('iframe');{name}f.srcdoc='<script>parent.seen.push(window.name)<\\/script>'+Math.random();true");
    check(&engine, &mut page, &next(""));
    let done = |engine: &Engine, page: &mut Page, n: usize| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while engine.eval_in_page(page, "seen.length") != n.to_string() && Instant::now() < deadline { engine.tick(page); std::thread::sleep(Duration::from_millis(2)); }
    };
    done(&engine, &mut page, 2);
    check(&engine, &mut page, &next("f.name='second';"));
    done(&engine, &mut page, 3);
    assert_eq!(engine.eval_in_page(&mut page, "seen.join()"), "'first,own,second'");
}

fn with_policies(policies: &[String]) -> (Engine, Page) {
    let (mut owner, _) = isolated(OWNER);
    let mut loaded = owner.loader.load_html("<iframe src='https://child.test/a'></iframe>", url(OWNER), VIEW);
    loaded.csp_headers = policies.iter().map(|policy| (policy.clone(), false)).collect();
    let page = owner.build_page(loaded, VIEW);
    (owner, page)
}

#[test]
fn a_long_content_security_policy_goes_whole_with_the_frame() {
    let sources = |n: usize| (0..n).map(|i| format!("https://source-{i}.test")).collect::<Vec<_>>().join(" ");
    // Over 4 KiB, and more than 16 policies: each one must allow the frame.
    let mut policies = vec![format!("frame-src {} https://child.test", sources(1000))];
    policies.extend((0..20).map(|i| format!("frame-src https://child.test https://only-{i}.test")));
    let (owner, mut page) = with_policies(&policies);
    let sent = first(&owner, &mut page);
    assert_eq!(sent.frame_policy.len(), 21);
    assert_eq!(sent.frame_policy[0], format!("{} https://child.test", sources(1000)));
    assert!(page.release_remote_request(sent.id, sent.navigation));
    assert!(page.remote_frames()[0].frame_policy.is_empty(), "the browser has them");
    // The last source decides: nothing is cut.
    let (owner, mut page) = with_policies(&[format!("frame-src {}", sources(1000))]);
    wait(&owner, &mut page, |p| !p.frames_loading());
    assert!(page.remote_frames().is_empty());
    let lines = page.take_console();
    assert!(lines.iter().any(|(_, line)| line.contains("https://child.test not loaded") && line.contains("does not allow")), "{lines:?}");
}

#[test]
fn a_content_security_policy_over_the_limit_blocks_the_frame_and_says_so() {
    let (owner, mut page) = with_policies(&[format!("frame-src https://child.test {}", "https://long.test ".repeat(MAX_SOURCE_LIST / 18 + 1))]);
    wait(&owner, &mut page, |p| !p.frames_loading());
    assert!(page.remote_frames().is_empty());
    let lines = page.take_console();
    assert!(lines.iter().any(|(_, line)| line.contains("https://child.test not loaded") && line.contains("over the limit")), "{lines:?}");
}
