use super::*;
use crate::gui::ipc::wire::{from_bytes, to_bytes};
use rabbithole_engine::net::{CacheMode, CredentialsMode, RedirectMode, RequestMode};

const PARENT: &str = "https://parent.test:8443";
const TOP: &str = "https://top.test";
const CHILD: &str = "https://child.test/frame";

fn frame(id: u64) -> RemoteFrame {
    RemoteFrame {
        name: format!("context-{id}"),
        id,
        navigation: 7,
        request: Arc::new(Request::get(Url::parse_absolute(CHILD).unwrap()).with_dest(Destination::IFrame)),
        placement_only: false,
        anchor: RemoteAnchor::Document,
        rect: Rect::new(-8.0, 20.0, 160.0, 120.0),
        clip: Rect::new(0.0, 20.0, 152.0, 100.0),
        interactive: true,
        warped: false,
        ancestors: vec![PARENT.into(), TOP.into()],
        scripts_disabled: true,
        margins: Default::default(), forms_disabled: false,
        origin_sandboxed: false, sandbox_flags: 0, popups_disabled: false, apps_disabled: false, top_disabled: false, top_unasked: false,
        frame_policy: Vec::new(),
        containers: Vec::new(),
        fullscreen: false,
        dark: false,
    }
}

fn snapshot(frames: Vec<RemoteFrame>) -> Snapshot {
    Snapshot { revision: 3, sender: Default::default(), frames }
}

fn sample_post() -> Body {
    Body { content_type: "application/x-www-form-urlencoded".into(), data: b"sample=frame".to_vec() }
}

#[test]
fn snapshot_round_trips_geometry_policy_and_a_form() {
    let mut post = frame(2);
    let mut request = Request::post(post.request.url.clone(), sample_post()).with_dest(Destination::IFrame);
    request.referer = Url::parse_absolute("https://parent.test:8443/private/path");
    request.referrer_policy = ReferrerPolicy::Origin;
    post.request = Arc::new(request);
    post.forms_disabled = true;
    post.margins = FrameMargins { width: Some(0), height: Some(MAX_PAGE_MARGIN) };
    post.frame_policy = vec!["'self' https://child.test".into()];
    let data = to_bytes(&snapshot(vec![frame(1), post]));
    let decoded = from_bytes::<Snapshot>(&data).unwrap();
    assert_eq!(decoded.revision, 3);
    assert_eq!(decoded.frames.len(), 2);
    assert_eq!(decoded.frames[0].request.method, "GET");
    assert!(decoded.frames[0].request.body.is_none());
    let post = &decoded.frames[1];
    assert_eq!((post.id, post.navigation), (2, 7));
    assert_eq!(post.rect, frame(2).rect);
    assert_eq!(post.clip, frame(2).clip);
    assert!(post.interactive && post.scripts_disabled && post.forms_disabled);
    assert_eq!(post.margins, FrameMargins { width: Some(0), height: Some(MAX_PAGE_MARGIN) });
    assert_eq!(post.ancestors, [PARENT, TOP]);
    assert_eq!(post.name, "context-2");
    assert_eq!(post.frame_policy, ["'self' https://child.test"]);
    assert_eq!(post.request.dest, Destination::IFrame);
    assert_eq!(post.request.method, "POST");
    assert_eq!(post.request.referrer_policy, ReferrerPolicy::Origin);
    assert_eq!(post.request.referer.as_ref().unwrap().to_string(), format!("{PARENT}/"));
    assert_eq!(post.request.body.as_ref().unwrap().data, sample_post().data);
    assert_eq!(to_bytes(&decoded), data);
}

fn sticky() -> StickyAnchor {
    StickyAnchor {
        border: Rect::new(-8.0, 20.0, 160.0, 120.0),
        margin: Rect::new(-12.0, 16.0, 168.0, 128.0),
        container: Rect::new(0.0, 0.0, 320.0, 1200.0),
        viewport: (320.0, 400.0),
        inset: [Some(8.5), Some(3.0), Some(0.0), Some(-5.0)],
    }
}

#[test]
fn snapshot_anchor_round_trips_independently_of_interactivity() {
    let a = sticky();
    let mixed = StickyAnchor { inset: [None, Some(-2.0), None, Some(4.0)], ..a };
    let modes = [RemoteAnchor::Document, RemoteAnchor::Viewport, RemoteAnchor::Sticky(a), RemoteAnchor::Sticky(mixed)];
    for interactive in [false, true] {
        let frames = modes.into_iter().enumerate().map(|(i, anchor)| RemoteFrame {
            anchor, interactive, placement_only: i != 0, name: String::new(), frame_policy: Vec::new(), ..frame(i as u64 + 1)
        }).collect();
        let data = to_bytes(&snapshot(frames));
        let decoded = from_bytes::<Snapshot>(&data).unwrap();
        assert_eq!(decoded.frames.len(), modes.len());
        for (i, (child, anchor)) in decoded.frames.iter().zip(modes).enumerate() {
            assert_eq!(child.anchor, anchor);
            assert_eq!(child.interactive, interactive);
            assert_eq!(child.placement_only, i != 0);
        }
        assert_eq!(to_bytes(&decoded), data);
    }
}

#[test]
fn snapshot_warped_flag_round_trips_with_every_anchor_and_input_mode() {
    let modes = [RemoteAnchor::Document, RemoteAnchor::Viewport, RemoteAnchor::Sticky(sticky())];
    for (warped, interactive) in [(false, false), (false, true), (true, false), (true, true)] {
        let frames = modes.into_iter().enumerate().map(|(i, anchor)| RemoteFrame {
            anchor, interactive, warped, clip: Rect::new(-50.0, -30.0, 400.0, 300.0), ..frame(i as u64 + 1)
        }).collect();
        let decoded = from_bytes::<Snapshot>(&to_bytes(&snapshot(frames))).unwrap();
        for (child, anchor) in decoded.frames.iter().zip(modes) {
            assert_eq!((child.anchor, child.interactive, child.warped), (anchor, interactive, warped));
        }
    }
}

#[test]
fn snapshot_anchor_rejects_unknown_flags_bad_inset_tags_and_truncation() {
    let encoded = |anchor| to_bytes(&snapshot(vec![RemoteFrame { anchor, interactive: false, ..frame(1) }]));
    let mut document = encoded(RemoteAnchor::Document);
    let viewport = encoded(RemoteAnchor::Viewport);
    assert_eq!(document.len(), viewport.len());
    let offset = document.iter().zip(&viewport).position(|(a, b)| a != b).unwrap();
    assert_eq!((document[offset], viewport[offset]), (0, 2));
    assert_eq!(document[offset + 1..], viewport[offset + 1..]);
    for flags in (6..=u8::MAX).filter(|f| f & 0x7f >= 6) {
        document[offset] = flags;
        assert_eq!(from_bytes::<Snapshot>(&document).unwrap_err(), WireError::Invalid("remote frame placement"));
    }

    let mut data = encoded(RemoteAnchor::Sticky(sticky()));
    assert_eq!(data[offset], 4);
    assert_eq!(data.len(), viewport.len() + STICKY_BYTES);
    for len in 0..data.len() {
        assert!(from_bytes::<Snapshot>(&data[..len]).is_err(), "accepted prefix of length {len}");
    }
    // Three rectangles and the viewport precede the four present insets.
    for i in 0..4 {
        let tag = offset + 1 + 3 * 16 + 8 + i * 5;
        assert_eq!(data[tag], 1);
        data[tag] = 2;
        assert_eq!(from_bytes::<Snapshot>(&data).unwrap_err(), WireError::Invalid("option"));
        data[tag] = 1;
    }
}

#[test]
fn snapshot_anchor_rejects_bad_geometry_before_selection_and_on_receipt() {
    let reject = |anchor| {
        let child = RemoteFrame { anchor: RemoteAnchor::Sticky(anchor), ..frame(3) };
        assert!(descriptor_size(&child).is_none());
        assert!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![child.clone()]))).is_err());
        let (selected, denied) = Snapshot::select(vec![child, frame(4)], &HashSet::new());
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].id, 4);
        assert_eq!(denied, HashSet::from([(3, 7)]));
    };
    let a = sticky();
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 16_777_218.0, -16_777_218.0] {
        reject(StickyAnchor { border: Rect { x: invalid, ..a.border }, ..a });
        reject(StickyAnchor { margin: Rect { h: invalid, ..a.margin }, ..a });
        reject(StickyAnchor { container: Rect { y: invalid, ..a.container }, ..a });
        reject(StickyAnchor { viewport: (invalid, 400.0), ..a });
        reject(StickyAnchor { viewport: (320.0, invalid), ..a });
        for i in 0..4 {
            let mut bad = a;
            bad.inset[i] = Some(invalid);
            reject(bad);
        }
    }
    reject(StickyAnchor { viewport: (0.0, 400.0), ..a });
    reject(StickyAnchor { viewport: (320.0, -1.0), ..a });
    reject(StickyAnchor { border: Rect { h: -1.0, ..a.border }, ..a });
    reject(StickyAnchor { margin: Rect { w: -1.0, ..a.margin }, ..a });
    reject(StickyAnchor { container: Rect { h: -1.0, ..a.container }, ..a });
}

#[test]
fn snapshot_anchor_counts_sticky_geometry_against_the_existing_budget() {
    let mut child = frame(1);
    child.request = Arc::new(Request::post(child.request.url.clone(), sample_post()));
    let per_frame = (MAX_SNAPSHOT - 64) / 4;
    let padding = per_frame - descriptor_size(&child).unwrap();
    let body = Arc::make_mut(&mut child.request).body.as_mut().unwrap();
    body.data.resize(body.data.len() + padding, b'x');
    assert_eq!(descriptor_size(&child), Some(per_frame));

    let mut frames: Vec<_> = (1..=4).map(|id| RemoteFrame { id, ..child.clone() }).collect();
    frames[3].anchor = RemoteAnchor::Viewport;
    let (selected, denied) = Snapshot::select(frames.clone(), &HashSet::new());
    assert_eq!(selected.len(), 4);
    assert!(denied.is_empty());
    assert!(to_bytes(&snapshot(selected)).len() <= MAX_SNAPSHOT);

    frames[3].anchor = RemoteAnchor::Sticky(sticky());
    assert_eq!(descriptor_size(&frames[3]), Some(per_frame + STICKY_BYTES));
    let (selected, denied) = Snapshot::select(frames, &HashSet::new());
    assert_eq!(selected.len(), 3);
    assert_eq!(denied, HashSet::from([(4, 7)]));
}

#[test]
fn snapshot_rejects_truncation_duplicate_ids_and_excess_count() {
    let data = to_bytes(&snapshot(vec![frame(1)]));
    for len in 0..data.len() {
        assert!(from_bytes::<Snapshot>(&data[..len]).is_err(), "accepted prefix of length {len}");
    }
    assert!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![frame(1), frame(1)]))).is_err());
    assert!(from_bytes::<Snapshot>(&to_bytes(&Snapshot { revision: 0, sender: Default::default(), frames: vec![] })).is_err());

    let data = to_bytes(&snapshot((1..=MAX_FRAMES as u64 + 1).map(frame).collect()));
    assert_eq!(from_bytes::<Snapshot>(&data).unwrap_err(), WireError::Length((MAX_FRAMES + 1) as u64));
}

#[test]
fn snapshot_accepts_opaque_frames_but_rejects_invalid_geometry_and_opaque_owner_claims() {
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 16_777_218.0] {
        let mut candidate = frame(1);
        candidate.rect.x = invalid;
        assert!(descriptor_size(&candidate).is_none());
        assert!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![candidate]))).is_err());
    }
    let mut candidate = frame(1);
    candidate.clip.w = -1.0;
    assert!(descriptor_size(&candidate).is_none());
    candidate.clip.w = 1.0;
    candidate.origin_sandboxed = true;
    candidate.sandbox_flags = rabbithole_engine::script::SANDBOX_NO_TOP_NAVIGATION;
    let decoded = from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![candidate.clone()]))).unwrap();
    assert!(decoded.frames[0].origin_sandboxed);
    assert_eq!(decoded.frames[0].sandbox_flags, candidate.sandbox_flags);
    assert!(descriptor_size(&candidate).is_some());
    candidate.origin_sandboxed = false;
    candidate.ancestors = vec!["null".into()];
    assert!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![candidate]))).is_err());
}

#[test]
fn oversized_posts_and_snapshots_exhaust_only_their_own_budget() {
    let mut candidate = frame(1);
    let mut body = sample_post();
    body.data.resize(MAX_FORM, b'x');
    candidate.request = Arc::new(Request::post(candidate.request.url.clone(), body));
    assert!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![candidate.clone()]))).is_ok());

    let with_ids = |count| (1..=count).map(|id| RemoteFrame { id, ..candidate.clone() }).collect();
    let (selected, rejected) = Snapshot::select(with_ids(5), &HashSet::new());
    assert_eq!(selected.len(), 3);
    assert_eq!(rejected, HashSet::from([(4, 7), (5, 7)]));
    assert!(from_bytes::<Snapshot>(&to_bytes(&snapshot(selected))).is_ok());
    let oversized = to_bytes(&snapshot(with_ids(5)));
    assert_eq!(from_bytes::<Snapshot>(&oversized).unwrap_err(), WireError::Length(oversized.len() as u64));

    Arc::make_mut(&mut candidate.request).body.as_mut().unwrap().data.push(b'x');
    assert!(descriptor_size(&candidate).is_none());
    assert_eq!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![candidate]))).unwrap_err(),
               WireError::Length((MAX_FORM + 1) as u64));
}

#[test]
fn long_names_travel_whole_up_to_the_limits_of_a_frame_and_of_its_page() {
    let named = |id, len| RemoteFrame { name: "x".repeat(len), ..frame(id) };
    for len in [4096, 4097, 20_000, 200_000, MAX_NAME] {
        let (selected, denied) = Snapshot::select(vec![named(1, len)], &HashSet::new());
        assert!(denied.is_empty());
        assert_eq!(from_bytes::<Snapshot>(&to_bytes(&snapshot(selected))).unwrap().frames[0].name.len(), len);
    }
    // The page's share: the frame past it starts, without its name.
    let full = (MAX_PAGE_NAMES / MAX_NAME) as u64;
    let (selected, denied) = Snapshot::select((1..=full + 1).map(|id| named(id, MAX_NAME)).collect(), &HashSet::new());
    assert!(denied.is_empty());
    assert_eq!(selected.iter().filter(|f| f.name.len() == MAX_NAME).count() as u64, full);
    assert!(selected.last().unwrap().name.is_empty());
    assert!(from_bytes::<Snapshot>(&to_bytes(&snapshot(selected))).is_ok());
    let over = snapshot((1..=full + 1).map(|id| named(id, MAX_NAME)).collect());
    assert!(from_bytes::<Snapshot>(&to_bytes(&over)).is_err(), "the browser counts them too");
}

#[test]
fn a_refused_frame_says_which_limit_it_passed() {
    let mut long = frame(1);
    Arc::make_mut(&mut long.request).url = Url::parse_absolute(&format!("{CHILD}?{}", "x".repeat(policy::MAX_URL))).unwrap();
    assert!(refusal(&long).contains("its address has"), "{}", refusal(&long));
    let deep = RemoteFrame { ancestors: vec![TOP.into(); MAX_DEPTH + 1], ..frame(1) };
    assert!(refusal(&deep).contains("frames deep"));
}

#[test]
fn frame_source_lists_have_independent_count_and_byte_limits() {
    let mut candidate = frame(1);
    candidate.frame_policy = vec!["x".repeat(4096); rabbithole_engine::MAX_POLICIES];
    assert!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![candidate.clone()]))).is_ok());
    candidate.frame_policy.push("'self'".into());
    assert!(descriptor_size(&candidate).is_none());
    assert!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![candidate.clone()]))).is_err());
    let one = rabbithole_engine::MAX_SOURCE_LIST;
    candidate.frame_policy = vec!["x".repeat(one)];
    assert_eq!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![candidate.clone()]))).unwrap().frames[0].frame_policy, candidate.frame_policy);
    candidate.frame_policy = vec!["x".repeat(one); 5];
    assert!(descriptor_size(&candidate).is_none(), "all of them have a limit too");
    candidate.frame_policy = vec!["x".repeat(one + 1)];
    assert!(descriptor_size(&candidate).is_none());
    assert_eq!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![candidate]))).unwrap_err(), WireError::Length(one as u64 + 1));
}

#[test]
fn navigation_preserves_the_form_but_replaces_renderer_authority() {
    let mut source = Request::post(Url::parse_absolute(CHILD).unwrap(), sample_post());
    source.headers = vec![("Cookie".into(), "fixture=1".into()), ("Authorization".into(), "fixture".into())];
    source.set_client(rabbithole_engine::net::Initiator::of(&Url::parse_absolute("https://forged.test/claim").unwrap()));
    source.referer = Url::parse_absolute("https://forged.test/private");
    source.mode = Some(RequestMode::Cors);
    source.credentials = CredentialsMode::Omit;
    source.cache = CacheMode::NoStore;
    source.redirect = RedirectMode::Error;
    source.follow_redirects = false;
    source.referrer_policy = ReferrerPolicy::Origin;

    let trusted = navigation(&source, PARENT, false).unwrap();
    assert_eq!(trusted.url, source.url);
    assert_eq!(trusted.method, "POST");
    let body = trusted.body.clone().unwrap();
    assert_eq!(body.content_type, sample_post().content_type);
    assert_eq!(body.data, sample_post().data);
    assert!(trusted.headers.is_empty());
    assert_eq!(trusted.client().creator().unwrap().origin(), PARENT);
    assert_eq!(trusted.referer.unwrap().origin(), PARENT);
    assert_eq!(trusted.dest, Destination::IFrame);
    assert_eq!(trusted.referrer_policy, ReferrerPolicy::Origin);
    assert_eq!(trusted.mode, None);
    assert_eq!(trusted.credentials, CredentialsMode::Include);
    assert_eq!(trusted.cache, CacheMode::Default);
    assert_eq!(trusted.redirect, RedirectMode::Follow);
    assert!(trusted.follow_redirects);
    let isolated = navigation(&source, PARENT, true).unwrap();
    assert!(isolated.headers.is_empty());
    assert_eq!(isolated.client().origin().as_deref(), Some("null"));
    assert_eq!(isolated.client().creator().unwrap().origin(), PARENT);
    assert_eq!(isolated.credentials, CredentialsMode::Omit);
    assert_eq!(isolated.cache, CacheMode::NoStore);

    assert!(navigation(&source, "https://parent.test:8443/forged-path", false).is_none());
    source.body.as_mut().unwrap().content_type = "application/json".into();
    assert!(navigation(&source, PARENT, false).is_none());
    source.body.as_mut().unwrap().content_type = "text/plain\r\nX-Forged: 1".into();
    assert!(navigation(&source, PARENT, false).is_none());
    for target in ["https://name:password@child.test/frame", "file:///fixture", "data:text/html,test"] {
        assert!(navigation(&Request::get(Url::parse_absolute(target).unwrap()), PARENT, true).is_none());
    }
}

#[test]
fn ancestry_keeps_the_browser_known_suffix_and_the_owner() {
    let owner = Url::parse_absolute(&format!("{PARENT}/document")).unwrap();
    let inherited = vec!["https://middle.test".into(), TOP.into()];
    let chain = vec![PARENT.into(), PARENT.into(), "https://middle.test".into(), TOP.into()];
    assert!(valid_chain(&chain, &owner, &inherited));
    assert!(!valid_chain(&chain[2..], &owner, &inherited));
    assert!(!valid_chain(&chain, &owner, &[TOP.into(), "https://middle.test".into()]));
    let mut forged = chain.clone();
    forged[0] = "https://forged.test".into();
    assert!(!valid_chain(&forged, &owner, &inherited));
    forged[0] = "https://sub.parent.test".into();
    assert!(!valid_chain(&forged, &owner, &inherited));
    forged[0] = "https://parent.test:4443".into();
    assert!(!valid_chain(&forged, &owner, &inherited));
    forged[0] = "https://sub.parent.test/path".into();
    assert!(!valid_chain(&forged, &owner, &inherited));

    let mut params = Embedding {
        name: "búsqueda".into(),
        partition: 9,
        ancestors: chain,
        origin_sandboxed: true, sandbox_flags: rabbithole_engine::script::SANDBOX_NO_MODALS,
        scripts_disabled: false,
        margins: FrameMargins { width: Some(0), height: None }, forms_disabled: true, popups_disabled: false,
        frame_policy: Vec::new(),
        delegation: Default::default(),
    };
    let data = to_bytes(&params);
    let decoded = from_bytes::<Embedding>(&data).unwrap();
    assert_eq!(decoded.partition, 9);
    assert!(decoded.origin_sandboxed);
    assert_eq!(decoded.sandbox_flags, params.sandbox_flags);
    assert_eq!(decoded.name, "búsqueda");
    assert_eq!(decoded.margins, params.margins);
    let mut large = frame(3);
    large.name = "x".repeat(MAX_NAME + 1);
    assert_eq!(descriptor_size(&large), None);
    assert!(refusal(&large).starts_with("not loaded"));
    assert!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![large]))).is_err());
    let wide = FrameMargins { width: Some(MAX_PAGE_MARGIN + 1), height: None };
    assert_eq!(descriptor_size(&RemoteFrame { margins: wide, ..frame(3) }), None);
    assert!(from_bytes::<Embedding>(&to_bytes(&Embedding { margins: wide, ..params.clone() })).is_err());
    let oversized = Embedding { name: "x".repeat(MAX_NAME + 1), ..params.clone() };
    assert!(from_bytes::<Embedding>(&to_bytes(&oversized)).is_err());
    assert_eq!(decoded.ancestors, params.ancestors);
    assert!(!decoded.scripts_disabled && decoded.forms_disabled);
    params.ancestors.push("https://one-more.test".into());
    assert!(from_bytes::<Embedding>(&to_bytes(&params)).is_err());
    params.ancestors = inherited;
    params.partition = 0;
    assert!(from_bytes::<Embedding>(&to_bytes(&params)).is_err());
}

#[test]
fn messages_check_routes_origin_and_size_before_delivery() {
    let mut message = RemoteMessage { id: 8, navigation: 2, data: "sample".into(), target_origin: TOP.into(), ..Default::default() };
    let data = to_bytes(&message);
    let decoded = from_bytes::<RemoteMessage>(&data).unwrap();
    assert_eq!((decoded.id, decoded.navigation), (8, 2));
    assert_eq!(decoded.data, "sample");
    assert_eq!(decoded.target_origin, TOP);
    assert!(from_bytes::<RemoteMessage>(&data[..data.len() - 1]).is_err());
    message.navigation = 0;
    assert!(from_bytes::<RemoteMessage>(&to_bytes(&message)).is_err());
    message.id = 0;
    assert!(from_bytes::<RemoteMessage>(&to_bytes(&message)).is_ok());
    message.data = "x".repeat(MAX_MESSAGE + 1);
    assert_eq!(from_bytes::<RemoteMessage>(&to_bytes(&message)).unwrap_err(), WireError::Length((MAX_MESSAGE + 1) as u64));
    message.data.clear();
    message.target_origin = "x".repeat(policy::MAX_ORIGIN + 1);
    assert!(from_bytes::<RemoteMessage>(&to_bytes(&message)).is_err());

    assert!(message_allowed("*", PARENT, TOP));
    assert!(message_allowed(TOP, PARENT, TOP));
    assert!(message_allowed("/", PARENT, PARENT));
    assert!(!message_allowed(" * ", PARENT, TOP));
    assert!(!message_allowed(" / ", PARENT, PARENT));
    assert!(!message_allowed("/", PARENT, TOP));
    assert!(!message_allowed("https://top.test:444", PARENT, TOP));
    assert!(!message_allowed("https://forged.test", PARENT, TOP));
    assert!(message_allowed("*", "null", TOP));
    assert!(message_allowed(TOP, "null", TOP));
    assert!(!message_allowed(PARENT, "null", TOP));
    assert!(!message_allowed("/", "null", TOP));
    assert!(message_allowed("*", PARENT, "null"));
    for target in ["/", PARENT, "null", " * "] {
        assert!(!message_allowed(target, PARENT, "null"));
        assert!(!message_allowed(target, "null", "null"));
    }
    assert!(!message_allowed("*", "null#42", TOP));
    assert!(!message_allowed("*", PARENT, "https://top.test/private-path"));
}

#[test]
fn placement_carries_no_body_and_denial_survives_free_capacity() {
    let mut placed = frame(3);
    placed.placement_only = true;
    placed.name.clear();
    placed.frame_policy.clear();
    placed.request = Arc::new(Request::new("POST", placed.request.url.clone()));
    let data = to_bytes(&snapshot(vec![placed.clone()]));
    let decoded = from_bytes::<Snapshot>(&data).unwrap();
    let update = &decoded.frames[0];
    assert!(update.placement_only);
    assert_eq!(update.request.method, "POST");
    assert!(update.request.body.is_none());
    assert!(navigation(&update.request, PARENT, false).is_none());
    assert_eq!(to_bytes(&decoded), data);

    let denied = HashSet::from([(3, 7)]);
    let named = RemoteFrame { name: "late".into(), ..placed.clone() };
    assert!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![named]))).is_err(), "a placement brings no name");
    let (selected, rejected) = Snapshot::select(vec![placed.clone(), frame(4)], &denied);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].id, 4);
    assert_eq!(rejected, denied);
    let mut fresh = frame(3);
    fresh.navigation += 1;
    let (selected, rejected) = Snapshot::select(vec![fresh], &denied);
    assert_eq!(selected.len(), 1);
    assert!(rejected.is_empty());

    Arc::make_mut(&mut placed.request).body = Some(sample_post());
    assert!(descriptor_size(&placed).is_none());
    assert!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![placed]))).is_err());
    let mut empty_post = frame(1);
    Arc::make_mut(&mut empty_post.request).method = "POST".into();
    assert!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![empty_post]))).is_err());
}

#[test]
fn random_bytes_never_panic_the_message_decoder_and_valid_results_respect_the_route_rules() {
    let mut state = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || { state ^= state << 13; state ^= state >> 7; state ^= state << 17; state };
    for round in 0..20_000 {
        let len = (next() % 96) as usize;
        let mut bytes: Vec<u8> = (0..len).map(|_| next() as u8).collect();
        // Half of the inputs keep sane little-endian lengths near the front.
        if round % 2 == 0 && bytes.len() >= 24 { bytes[16..24].fill(0); bytes[4..8].fill(0); }
        if let Ok(m) = from_bytes::<RemoteMessage>(&bytes) {
            assert_eq!(m.id == 0, m.navigation == 0);
            assert!((m.hop as usize) < MAX_DEPTH && (m.id != 0 || m.desc == 0));
            assert!(m.data.len() <= MAX_MESSAGE && m.target_origin.len() <= policy::MAX_ORIGIN);
        }
    }
    let ok = RemoteMessage { id: 3, navigation: 4, hop: 3, desc: 9, ..Default::default() };
    assert!(from_bytes::<RemoteMessage>(&to_bytes(&ok)).is_ok());
    for (hop, desc, id) in [(4u32, 0u64, 3u64), (u32::MAX, 0, 3), (0, 5, 0)] {
        let bad = RemoteMessage { id, navigation: id, hop, desc, ..Default::default() };
        assert!(from_bytes::<RemoteMessage>(&to_bytes(&bad)).is_err(), "{hop} {desc} {id}");
    }
}

#[test]
fn sibling_lists_and_message_routes_have_independent_bounds() {
    use crate::gui::content::ToContent;
    let sibling = |token| RemoteSibling { token, name: format!("peer-{token}") };
    let list = |peers| to_bytes(&ToContent::RemoteSiblings { origin: PARENT.into(), peers });
    let valid = list(vec![sibling(31), sibling(0)]);
    assert!(matches!(from_bytes::<ToContent>(&valid), Ok(ToContent::RemoteSiblings { peers, .. }) if peers == [sibling(31), sibling(0)]));
    for n in 0..valid.len() { assert!(from_bytes::<ToContent>(&valid[..n]).is_err()); }
    for bad in [
        vec![sibling(1)], vec![sibling(0), sibling(0)], vec![sibling(0), sibling(8), sibling(8)],
        vec![sibling(0), RemoteSibling { name: "x".repeat(MAX_SIBLING_NAME + 1), token: 3 }],
        (0..=MAX_FRAMES as u64).map(sibling).collect(),
    ] {
        assert!(from_bytes::<ToContent>(&list(bad)).is_err());
    }
    let plain = RemoteMessage { sibling: 9, ..Default::default() };
    assert_eq!(from_bytes::<RemoteMessage>(&to_bytes(&plain)).unwrap().sibling, 9);
    for other in [
        RemoteMessage { frame: 1, ..plain.clone() }, RemoteMessage { hop: 1, ..plain.clone() },
        RemoteMessage { id: 2, navigation: 1, ..plain.clone() }, RemoteMessage { desc: 1, ..plain },
    ] {
        assert!(from_bytes::<RemoteMessage>(&to_bytes(&other)).is_err());
    }
}

#[test]
fn frame_containers_round_trip_within_bounds_and_the_sender_is_never_on_the_wire() {
    use rabbithole_engine::{FrameContainer, MAX_ALLOW, MAX_PERMISSIONS_HEADER};
    let good = FrameContainer {
        allow: Some("autoplay; fullscreen".into()), allowfullscreen: true,
        declared_origin: TOP.into(), header: Some("camera=()".into()),
    };
    let with = |containers: Vec<FrameContainer>| RemoteFrame { containers, fullscreen: true, ..frame(1) };
    let mut sent = snapshot(vec![with(vec![good.clone(), FrameContainer { declared_origin: "null".into(), ..Default::default() }])]);
    // A renderer's idea of what it holds is not transported.
    sent.sender = Sender { granted: u64::MAX, header: Some("camera=*".into()) };
    let got = from_bytes::<Snapshot>(&to_bytes(&sent)).unwrap();
    assert_eq!(got.frames[0].containers, sent.frames[0].containers);
    assert!(got.frames[0].fullscreen);
    // The element's color scheme crosses with its placement.
    for dark in [false, true] {
        let bytes = to_bytes(&snapshot(vec![RemoteFrame { dark, ..frame(1) }]));
        assert_eq!(from_bytes::<Snapshot>(&bytes).unwrap().frames[0].dark, dark);
    }
    assert_eq!(got.sender, Sender::default());
    for bad in [
        vec![good.clone(); 3],
        vec![FrameContainer { allow: Some("x".repeat(MAX_ALLOW + 1)), ..good.clone() }],
        vec![FrameContainer { header: Some("x".repeat(MAX_PERMISSIONS_HEADER + 1)), ..good.clone() }],
        vec![FrameContainer { declared_origin: "https://child.test/path".into(), ..good.clone() }],
        vec![FrameContainer { declared_origin: String::new(), ..good.clone() }],
    ] {
        let frame = with(bad);
        assert_eq!(descriptor_size(&frame), None, "{:?}", frame.containers);
        assert!(from_bytes::<Snapshot>(&to_bytes(&snapshot(vec![frame]))).is_err());
    }
    let data = to_bytes(&snapshot(vec![with(vec![good])]));
    for end in 0..data.len() {
        assert!(from_bytes::<Snapshot>(&data[..end]).is_err(), "truncated at {end}");
    }
}
