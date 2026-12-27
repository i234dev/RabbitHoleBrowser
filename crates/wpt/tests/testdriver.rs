use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Viewport};

#[test]
fn element_action_origins_use_the_first_nonempty_client_rect_clipped_to_the_viewport() {
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let markup = format!(
        "<!doctype html><script>window.test_driver_internal = {{}};\n{}</script>",
        include_str!("../../wptserve/src/testdriver-vendor.js"),
    );
    let mut page = engine.load_html(
        &markup,
        Url::parse("https://example.test/").unwrap(),
        Viewport { width: 800.0, height: 600.0 },
    );
    let out = engine.eval_in_page(&mut page, r#"(() => {
        let request;
        console.log = line => { request = JSON.parse(line.slice('@@TD@@'.length)); };
        const element = document.createElement('span');
        element.getClientRects = () => [
            new DOMRect(5, 5, 0, 20),
            new DOMRect(-100, -70, 181, 101),
            new DOMRect(100, 100, 200, 200)
        ];
        test_driver_internal.action_sequence([
            {type: 'pointer', actions: [
                {type: 'pointerMove', origin: element, x: 3, y: -2},
                {type: 'pointerMove', origin: 'pointer', x: 7, y: -5},
                {type: 'pointerMove', origin: 'viewport', x: 20, y: 30}
            ]},
            {type: 'wheel', actions: [
                {type: 'scroll', origin: element, x: 1, y: -1, deltaY: 10}
            ]}
        ]);
        return request.sources.flatMap(source => source.actions)
            .map(action => [action.origin, action.x, action.y].join(',')).join('|');
    })()"#);
    assert_eq!(out.trim_matches('\''), "viewport,43,13|pointer,7,-5|viewport,20,30|viewport,41,14");
}
