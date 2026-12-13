//! Boxless controls must not inherit a container's geometry in CSSOM.
use rabbithole_engine::dom::NodeData;
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(body: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    let page = engine.load_html(
        &format!("<!doctype html><style>html,body{{margin:0;padding:0;font:16px/20px sans-serif}}</style>{body}"),
        Url::parse("https://example.test/controls").unwrap(),
        Viewport { width: 800., height: 600. },
    );
    (engine, page)
}

fn eval(engine: &Engine, page: &mut Page, script: &str) -> String {
    engine.eval_in_page(page, script).trim_matches(|c| c == '\'' || c == '"').to_string()
}

#[test]
fn boxless_controls_and_contents_return_no_client_rects() {
    let (engine, mut page) = load(r#"
      <form id=container style="width:380px;height:96px">
        <div id=password style="display:none"><input id=hiddenChild type=password></div>
        <input id=hiddenInput type=hidden>
        <span id=hiddenInline style="display:none">hidden</span>
        <div id=contents style="display:contents"><div id=child style="width:20px;height:30px"></div></div>
      </form>
      <div id=invisible style="visibility:hidden;width:40px;height:17px"></div>
      <div id=transparent style="opacity:0;width:35px;height:19px"></div>
      <div id=empty style="position:absolute;left:33px;top:45px;width:0;height:0"></div>
      <div style="height:2000px"></div>
    "#);
    for id in ["password", "hiddenChild", "hiddenInput", "hiddenInline", "contents"] {
        let node = page.doc.element_by_id(id).unwrap();
        assert!(page.layout_rect_of(node).is_none(), "#{id}");
        assert!(page.client_rects_of(node).is_empty(), "#{id}");
        assert!(page.client_rect_of(node).is_none(), "#{id}");
    }
    // The visual fallback remains available for existing GUI/anchor callers.
    let hidden = page.doc.element_by_id("password").unwrap();
    let container = page.doc.element_by_id("container").unwrap();
    assert_eq!(page.rect_of(hidden), page.rect_of(container));
    let result = eval(&engine, &mut page, r#"
      function zero(id) {
        const element=document.getElementById(id),r=element.getBoundingClientRect();
        return [r.x,r.y,r.width,r.height,element.getClientRects().length,element.offsetWidth,element.offsetHeight].join(',');
      }
      ['password','hiddenChild','hiddenInput','hiddenInline','contents'].map(zero).join('|')
    "#);
    assert_eq!(result, ["0,0,0,0,0,0,0"; 5].join("|"));
    let result = eval(&engine, &mut page, r#"
      ['child','invisible','transparent'].map(id=>{
        const e=document.getElementById(id),r=e.getBoundingClientRect();
        return [r.width,r.height,e.getClientRects().length].join(',');
      }).join('|')
    "#);
    assert_eq!(result, "20,30,1|40,17,1|35,19,1");
    assert_eq!(eval(&engine, &mut page, "const r=document.getElementById('empty').getBoundingClientRect();[r.x,r.y,r.width,r.height,document.getElementById('empty').getClientRects().length].join(',')"), "33,45,0,0,1");
    assert_eq!(eval(&engine, &mut page, "window.scrollTo(0,300); ['password','hiddenChild','hiddenInput','hiddenInline','contents'].map(zero).join('|')"), ["0,0,0,0,0,0,0"; 5].join("|"));
}

#[test]
fn client_geometry_tracks_detachment_and_display_changes() {
    let (engine, mut page) = load("<div id=host><input id=field style='display:block;width:80px;height:20px;padding:0;border:0'></div>");
    let result = eval(&engine, &mut page, r#"
      const field=document.getElementById('field'),host=document.getElementById('host');
      function box(){const r=field.getBoundingClientRect();return [r.width,r.height,field.getClientRects().length].join(',');}
      const results=[box()];
      host.style.display='none';results.push(box());
      host.style.display='block';results.push(box());
      field.remove();results.push(box());
      host.appendChild(field);results.push(box());
      field.style.display='none';results.push(box());
      results.join('|')
    "#);
    assert_eq!(result, "80,20,1|0,0,0|80,20,1|0,0,0|80,20,1|0,0,0");
}

#[test]
fn client_geometry_keeps_viewport_fixed_boxes_in_place_during_scroll() {
    let (engine, mut page) = load(r#"
        <div id=fixed style="position:fixed;top:20px;left:30px"><span id=inline>Fixed text</span></div>
        <div style="position:absolute;top:700px;left:0;transform:translateY(10px)">
            <div id=contained style="position:fixed;top:10px;left:0">Local fixed box</div>
        </div>
        <dialog id=modal><span id=inside>Centered dialog</span></dialog>
        <div style="height:2000px"></div>
    "#);
    let result = eval(&engine, &mut page, r#"
        const find = id => document.getElementById(id);
        const top = id => find(id).getBoundingClientRect().top;
        const lineTop = id => find(id).getClientRects()[0].top;
        const near = (a, b) => Math.abs(a - b) < 0.01;
        find('modal').showModal();
        const props = [top('fixed'), lineTop('inline'), top('modal'), lineTop('inside')];
        const containedTop = top('contained');
        window.scrollTo(0, 300);
        const scrolled = [top('fixed'), lineTop('inline'), top('modal'), lineTop('inside')];
        [window.scrollY === 300,
         near(scrolled[0], 20),
         near(scrolled[2], (innerHeight - find('modal').offsetHeight) / 2),
         props.every((value, i) => near(value, scrolled[i])),
         near(top('contained'), containedTop - 300)].join(',');
    "#);
    assert_eq!(result, "true,true,true,true,true");
}

#[test]
fn sticky_client_rects_follow_the_viewport_while_offsets_track_positioning() {
    let (engine, mut page) = load(r#"
        <body style="height:3000px">
        <header id=bar style="position:sticky;top:0;height:50px"><span id=label>One<br>Two</span></header>
        <div style="position:fixed;top:42px;width:200px;height:250px">
            <div id=local style="position:sticky;top:0;height:20px"></div>
        </div>
    "#);
    let result = eval(&engine, &mut page, r#"
        const bar = document.getElementById('bar'), label = document.getElementById('label');
        const local = document.getElementById('local');
        const tops = () => [bar.getBoundingClientRect().top, bar.getClientRects()[0].top,
            label.getBoundingClientRect().top, ...Array.from(label.getClientRects(), r => r.top)];
        const before = tops();
        const sample = y => {
            window.scrollTo(0, y);
            const after = tops();
            return [window.scrollY, bar.offsetTop, local.getBoundingClientRect().top,
                after.length === before.length && after.every((v, i) => Math.abs(v - before[i]) < 0.01)].join(',');
        };
        [sample(240), sample(192), sample(0)].join('|')
    "#);
    // The local viewport top stays at zero while the offset from the
    // document origin tracks the sticky displacement.
    assert_eq!(result, "240,240,42,true|192,192,42,true|0,0,42,true");
}

#[test]
fn sticky_client_rects_stop_at_the_containing_block() {
    let (engine, mut page) = load(r#"
        <body style="height:3000px">
        <div style="height:125px"></div>
        <section style="height:400px">
            <div id=bar style="position:sticky;top:10px;height:50px;transform:scaleY(2);transform-origin:0 0"></div>
        </section>
    "#);
    let result = eval(&engine, &mut page, r#"
        const bar = document.getElementById('bar');
        [80, 240, 500, 0].map(y => {
            window.scrollTo(0, y);
            return [bar.getBoundingClientRect().top, bar.getClientRects()[0].top, bar.offsetTop].join(',');
        }).join('|')
    "#);
    // Normal flow, stuck, clamped to the section's bottom, then reset.
    // The element's CSS scale does not multiply the offset.
    assert_eq!(result, "45,45,125|10,10,250|-25,-25,475|125,125,125");
}

#[test]
fn sticky_client_rects_follow_the_nearest_scrollport_in_both_axes() {
    let (engine, mut page) = load(r#"
        <body style="height:2200px">
        <div style="height:100px"></div>
        <div id=port style="width:200px;height:120px;overflow:auto;border:4px solid">
            <div style="width:900px;height:900px">
                <div id=bar style="position:sticky;left:8px;top:5px;width:80px;height:30px">
                    <div id=child style="width:5px;height:5px"></div>
                </div>
            </div>
        </div>
    "#);
    let result = eval(&engine, &mut page, r#"
        const port = document.getElementById('port'), bar = document.getElementById('bar');
        const child = document.getElementById('child');
        const sample = () => {
            const a = bar.getBoundingClientRect(), b = child.getClientRects()[0];
            return [port.scrollLeft, port.scrollTop, a.left, a.top, b.left, b.top,
                bar.offsetLeft, bar.offsetTop, child.offsetLeft, child.offsetTop].join(',');
        };
        port.scrollLeft = 80;
        port.scrollTop = 240;
        const first = sample();
        window.scrollTo(0, 50);
        [first, sample()].join('|')
    "#);
    // A static scroll container is between the sticky box and the body.
    // Its scroll offsets are restored exactly once, even after page scroll.
    assert_eq!(result, "80,240,12,109,12,109,92,349,0,0|80,240,12,59,12,59,92,349,0,0");
}

#[test]
fn scrolled_offsets_distinguish_missing_boxes_from_empty_ones() {
    let (engine, mut page) = load(r#"
        <div style="height:25px"></div>
        <div id=port style="position:relative;overflow:hidden;width:120px;height:120px;padding:8px">
            <div style="width:800px;height:700px">
                <div id=gone style="display:none"></div>
                <div id=contents style="display:contents"><div style="height:35px"></div></div>
                <div id=empty style="width:0;height:0"></div>
            </div>
        </div>
    "#);
    let result = eval(&engine, &mut page, r#"
        const port = document.getElementById('port');
        const sample = () => ['gone','contents','empty'].map(id => {
            const el = document.getElementById(id);
            return [el.offsetLeft, el.offsetTop].join(',');
        }).join('|');
        const first = sample();
        port.scrollLeft = 71;
        port.scrollTop = 100;
        [first, sample()].join('/');
    "#);
    assert_eq!(result, "0,0|0,0|8,43/0,0|0,0|8,43");
}

#[test]
fn sticky_offsets_use_the_padding_edge_and_ignore_transforms() {
    let (engine, mut page) = load(r#"
        <div id=port style="position:relative;overflow:hidden;border:4px solid;padding:7px;width:200px;height:200px">
            <div id=content style="width:900px;height:900px">
                <div id=bar style="position:sticky;left:20px;top:50px;width:100px;height:100px;border:3px solid;padding:7px 11px;transform:translate(31px,39px)">
                    <div id=child style="width:10px;height:10px"></div>
                </div>
            </div>
        </div>
    "#);
    let result = eval(&engine, &mut page, r#"
        const port = document.getElementById('port'), bar = document.getElementById('bar');
        const content = document.getElementById('content'), child = document.getElementById('child');
        const sample = () => [bar.offsetParent === port, child.offsetParent === bar,
            content.offsetLeft, content.offsetTop, bar.offsetLeft, bar.offsetTop,
            child.offsetLeft, child.offsetTop].join(',');
        port.scrollLeft = 75;
        port.scrollTop = 100;
        const before = sample();
        const spacer = document.createElement('div');
        spacer.style.height = '65px';
        content.insertBefore(spacer, bar);
        [before, sample()].join('|')
    "#);
    // Add the scroller's 7px padding to the scroll distance and inset.
    // The child shares that movement and remains at its parent's padding.
    assert_eq!(result, ["true,true,7,7,102,157,11,7"; 2].join("|"));
}

#[test]
fn deep_sticky_client_rects_apply_transforms_at_their_own_level() {
    let mut html = String::from("<div style='height:200px'></div><div style='height:2000px'>");
    for i in 0..24 {
        let transform = if i == 12 { ";transform:scaleY(2);transform-origin:0 0" } else { "" };
        html.push_str(&format!("<div style='position:sticky;top:{}px;height:{}px{transform}'>", 10 + i, 500 - 5 * i));
    }
    html.push_str("<div id=probe style='height:10px'></div>");
    html.push_str(&"</div>".repeat(25));
    let (engine, mut page) = load(&html);
    let result = eval(&engine, &mut page, r#"
        const probe = document.getElementById('probe');
        [0, 240, 192, 0].map(y => {
            window.scrollTo(0, y);
            return [probe.getBoundingClientRect().top, probe.getClientRects()[0].top].join(',');
        }).join('|')
    "#);
    // The box at 22px scales the last 11px of the sticky chain, so the
    // probe lands at 22 + 2 * 11. Returning to the top restores normal flow.
    assert_eq!(result, "200,200|44,44|44,44|200,200");
}

#[test]
fn sticky_offsets_respect_margins_and_an_already_stuck_parent() {
    let (engine, mut page) = load(r#"
        <div id=port style="position:relative;overflow:hidden;height:200px">
            <div style="height:500px">
                <div style="height:100px"></div>
                <div id=group style="height:300px">
                    <div style="height:100px"></div>
                    <div id=outer style="position:sticky;top:50px;height:100px">
                        <div id=inner style="position:sticky;top:60px;height:50px"></div>
                    </div>
                </div>
            </div>
        </div>
    "#);
    let result = eval(&engine, &mut page, r#"
        const port = document.getElementById('port'), group = document.getElementById('group');
        const outer = document.getElementById('outer'), inner = document.getElementById('inner');
        const sample = y => {
            port.scrollTop = y;
            return [group.offsetTop, outer.offsetTop, inner.offsetTop,
                outer.getBoundingClientRect().top, inner.getBoundingClientRect().top,
                inner.getClientRects()[0].top].join(',');
        };
        const nested = [100, 145, 200, 300].map(sample).join('|');
        outer.style.margin = '15px';
        const margins = [100, 200, 300].map(y => { port.scrollTop = y; return outer.offsetTop; });
        [nested, margins.join(',')].join('|')
    "#);
    // The inner box can stick first. Once both are stuck only the 10px
    // difference remains, until the containing block limits each box.
    // Margins constrain the endpoints but do not change the sticky inset.
    assert_eq!(result, "100,200,0,100,100,100|100,200,5,55,60,60|100,250,10,50,60,60|100,300,50,0,50,50|215,250,285");
}

#[test]
fn svg_fallback_stays_within_a_rendered_svg_subtree() {
    let (engine, mut page) = load(r#"
      <div style="width:380px;height:96px">
        <svg id=icon width=120 height=60><rect id=shape x=1 y=2 width=20 height=10/><g style="display:none"><rect id=hiddenShape width=10 height=10/></g></svg>
        <svg id=hiddenSvg style="display:none" width=120 height=60><rect id=hiddenSvgChild width=20 height=10/></svg>
      </div>
    "#);
    let result = eval(&engine, &mut page, r#"
      const icon=document.getElementById('icon').getBoundingClientRect(),shape=document.getElementById('shape').getBoundingClientRect();
      [icon.width===120,icon.height===60,shape.width>0&&shape.width<=icon.width,shape.height>0&&shape.height<=icon.height,
       ...['hiddenShape','hiddenSvg','hiddenSvgChild'].map(id=>{const e=document.getElementById(id),r=e.getBoundingClientRect();return r.width===0&&r.height===0&&e.getClientRects().length===0;})].join(',')
    "#);
    assert_eq!(result, "true,true,true,true,true,true,true");
}

#[test]
fn text_nodes_keep_rendered_parent_geometry_without_reviving_hidden_elements() {
    let (engine, mut page) = load("<div id=container style='width:380px'><span id=inline>short text</span><span id=contents style='display:contents'>visible text</span><span id=hidden style='display:none'>hidden text</span><div id=skipped style='content-visibility:hidden'><span id=skippedContents style='display:contents'>omitted text</span></div></div>");
    let inline = page.doc.element_by_id("inline").unwrap();
    let text = page.doc.descendants(inline).find(|&n| matches!(&page.doc.node(n).data, NodeData::Text(_))).unwrap();
    let rect = page.layout_rect_of(text).unwrap();
    assert!(rect.w > 0. && rect.w < 380., "{rect:?}");
    assert!(rect.h > 0.);
    assert_eq!(page.layout_rect_of(inline), Some(rect));
    let hidden = page.doc.element_by_id("hidden").unwrap();
    let hidden_text = page.doc.descendants(hidden).find(|&n| matches!(&page.doc.node(n).data, NodeData::Text(_))).unwrap();
    assert!(page.layout_rect_of(hidden_text).is_none());
    assert!(page.layout_rect_of(hidden).is_none());
    let contents = page.doc.element_by_id("contents").unwrap();
    let contents_text = page.doc.descendants(contents).find(|&n| matches!(&page.doc.node(n).data, NodeData::Text(_))).unwrap();
    let text_rect = page.layout_rect_of(contents_text).unwrap();
    // The flattened layout may retain only the container's owner ID. Keep
    // the previous bounded ancestor approximation, not character accuracy.
    assert!(text_rect.w > 0. && text_rect.w <= 380. && text_rect.h > 0., "{text_rect:?}");
    assert!(page.layout_rect_of(contents).is_none());
    assert!(page.client_rects_of(contents).is_empty());
    let skipped = page.doc.element_by_id("skippedContents").unwrap();
    let skipped_text = page.doc.descendants(skipped).find(|&n| matches!(&page.doc.node(n).data, NodeData::Text(_))).unwrap();
    assert!(page.layout_rect_of(skipped_text).is_none());
    assert_eq!(eval(&engine, &mut page, "document.getElementById('inline').remove(); 'removed'"), "removed");
    assert!(page.layout_rect_of(text).is_none());
    assert_eq!(eval(&engine, &mut page, "document.getElementById('contents').style.display='none'; document.getElementById('contents').getClientRects().length"), "0");
    assert!(page.layout_rect_of(contents_text).is_none());
}

#[test]
fn boxless_width_and_height_resolve_to_computed_values() {
    let (engine, mut page) = load(r#"
      <div style="display:none">
        <div id=autoW style="width:auto;padding:20px"></div>
        <div id=fixedW style="width:100px;padding:20px"></div>
        <div id=pctW style="width:50%"></div>
      </div>
      <div style="display:contents;height:30px" id=contentsH></div>
      <div id=visible style="width:100px;padding:20px"></div>
    "#);
    let get = |engine: &Engine, page: &mut Page, id: &str, prop: &str| {
        eval(engine, page, &format!("getComputedStyle(document.getElementById('{id}')).{prop}"))
    };
    assert_eq!(get(&engine, &mut page, "autoW", "width"), "auto");
    assert_eq!(get(&engine, &mut page, "fixedW", "width"), "100px");
    assert_eq!(get(&engine, &mut page, "pctW", "width"), "50%");
    assert_eq!(get(&engine, &mut page, "contentsH", "height"), "30px");
    assert_eq!(get(&engine, &mut page, "visible", "width"), "100px");
}
