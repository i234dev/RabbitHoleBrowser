use rabbithole_css::parse_stylesheet;
use rabbithole_style::{MatchState, MediaEnv, StyleEngine, StyleOptions, VtGroupSpec};

fn styles(css: &str, groups: &[VtGroupSpec]) -> rabbithole_style::VtStyles {
    let doc = rabbithole_html::parse("<html class=a><body><div id=x></div></body></html>");
    let sheets = [parse_stylesheet(css)];
    let env = MediaEnv { width: 800., height: 600., screen: true, scripting: true };
    let mut engine = StyleEngine::new(&sheets, &env);
    let opts = StyleOptions { state: &MatchState::default(), resolve_url: &|_, _| None, document_base: "" };
    let tree = engine.full(&doc, &sheets, &opts);
    let root = doc.html_element().unwrap();
    engine.view_transition_styles(&doc, &opts, &tree, root, groups).unwrap()
}

fn both(name: &str) -> VtGroupSpec {
    VtGroupSpec { name: name.into(), group_classes: vec![], old: Some(vec![]), new: Some(vec![]), ..Default::default() }
}

#[test]
fn view_transition_parts_have_the_user_agent_styles() {
    let s = styles("", &[both("root")]);
    assert_eq!(s.root.position, rabbithole_style::Position::Absolute);
    let g = &s.groups[0];
    assert_eq!(g.group.position, rabbithole_style::Position::Absolute);
    assert_eq!((g.group.animations[0].name.as_str(), g.group.animations[0].duration, g.group.animations[0].fill_mode.as_str()), ("-ua-view-transition-group-anim-root", 0.25, "both"));
    // The image pair runs no animation; the images inherit the timing of the group.
    assert!(g.pair.animations.iter().all(|a| a.name == "none"));
    assert_eq!(g.pair.animations[0].duration, 0.25);
    assert_eq!((g.old.as_ref().unwrap().animations[0].name.as_str(), g.old.as_ref().unwrap().animations[0].duration), ("-ua-view-transition-fade-out", 0.25));
    assert_eq!(g.new.as_ref().unwrap().animations[0].name, "-ua-view-transition-fade-in");
    assert_eq!(g.old.as_ref().unwrap().mix_blend_mode, 16, "plus-lighter on a pair");
}

#[test]
fn author_rules_match_by_name_class_and_only_child() {
    let css = "
        html::view-transition-group(*) { opacity: 0.5 }
        html::view-transition-group(foo) { opacity: 0.25 }
        html::view-transition-old(*):only-child { opacity: 0.125 }
        html::view-transition-new(*.k) { opacity: 0.75 }
        ::view-transition { opacity: 0.9 }
    ";
    let groups = [
        VtGroupSpec { name: "foo".into(), group_classes: vec![], old: Some(vec![]), new: None, ..Default::default() },
        VtGroupSpec { name: "bar".into(), group_classes: vec!["k".into()], old: Some(vec![]), new: Some(vec!["k".into()]), ..Default::default() },
    ];
    let s = styles(css, &groups);
    assert_eq!(s.root.opacity, 0.9);
    assert_eq!(s.groups[0].group.opacity, 0.25);
    assert_eq!(s.groups[1].group.opacity, 0.5);
    assert_eq!(s.groups[0].old.as_ref().unwrap().opacity, 0.125);
    assert_eq!(s.groups[1].old.as_ref().unwrap().opacity, 1.0);
    assert_eq!(s.groups[1].new.as_ref().unwrap().opacity, 0.75);
}

#[test]
fn the_group_geometry_is_a_user_agent_style_the_author_can_override() {
    let spec = VtGroupSpec { name: "a".into(), old: Some(vec![]), new: Some(vec![]), geometry: Some(((100.0, 50.0), [1.0, 0.0, 0.0, 1.0, 30.0, 40.0])), ..Default::default() };
    let s = styles("", std::slice::from_ref(&spec));
    let g = &s.groups[0].group;
    assert_eq!((g.width, g.height), (rabbithole_style::Length::Px(100.0), rabbithole_style::Length::Px(50.0)));
    let m = rabbithole_style::transform_matrix(&g.transform_ops(), 100.0, 50.0, 16.0);
    // About the center of the box: the matrix is the translation plus the compensation of the origin.
    let (ox, oy) = (50.0, 25.0);
    assert_eq!(rabbithole_style::multiply_matrix([1.0, 0.0, 0.0, 1.0, ox, oy], rabbithole_style::multiply_matrix(m, [1.0, 0.0, 0.0, 1.0, -ox, -oy])), [1.0, 0.0, 0.0, 1.0, 30.0, 40.0]);
    let s = styles("html::view-transition-group(a) { width: 10px; transform: rotate(90deg) }", &[spec]);
    assert_eq!(s.groups[0].group.width, rabbithole_style::Length::Px(10.0));
    assert_eq!(s.groups[0].group.height, rabbithole_style::Length::Px(50.0));
    assert!(s.groups[0].group.transform_ops().len() == 1);
}

#[test]
fn an_image_part_takes_object_fit_and_object_view_box() {
    let s = styles("html::view-transition-old(*) { object-view-box: inset(0 50px 0 0); object-fit: none; width: 100px; height: 100px }", &[both("a")]);
    let old = s.groups[0].old.as_ref().unwrap();
    assert_eq!(old.object_fit, rabbithole_style::ObjectFit::None);
    assert!(old.object_view_box.is_some());
}
