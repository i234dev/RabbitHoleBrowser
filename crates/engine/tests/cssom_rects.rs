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
        <svg id=icon width=120 height=60><rect id=shape x=1 y=2 width=20 height=10 /><g style="display:none"><rect id=hiddenShape width=10 height=10/></g></svg>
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

#[test]
fn auto_margins_resolve_to_used_values() {
    let (engine, mut page) = load(r#"
      <div style="display:flex;width:200px;height:100px"><p id=a style="margin:auto;width:50px;height:20px"></p></div>
      <div id=b style="width:100px;margin:0 auto"></div>
      <div id=c style="display:none;margin:auto"></div>
    "#);
    let s = eval(&engine, &mut page, "var g = id => getComputedStyle(document.getElementById(id)); [g('a').marginTop, g('a').marginLeft, g('b').marginLeft, g('c').marginLeft].join(',')");
    assert_eq!(s, "40px,75px,350px,auto");
}

#[test]
fn geometry_uses_the_physical_edges_and_direction_of_the_transformed_box() {
    let (engine, mut page) = load(r#"
      <div id=t style="position:absolute;left:30px;top:20px;border:3px solid;padding:7px;
          width:100px;height:80px;transform-origin:0 0;transform:translate(4px,6px) scale(2)">
        <div id=s style="position:absolute;left:11px;top:13px;margin:4px 5px 6px 7px;
            border:2px solid;padding:3px;width:30px;height:20px;transform-origin:0 0;transform:rotate(90deg)"></div>
      </div>"#);
    // Border origin (21,20) in the target. Its own 90-degree rotation
    // maps local (x,y) to (-y,x), then the target doubles both axes.
    let actual = eval(&engine, &mut page, r#"(() => {
        const s=document.getElementById('s'), t=document.getElementById('t');
        const q=s.getBoxQuads()[0];
        const from=t.convertPointFromNode({x:4,y:6,z:9,w:7},s,{fromBox:'content',toBox:'content'});
        const back=s.convertPointFromNode(from,t,{fromBox:'content',toBox:'content'});
        const m=t.convertPointFromNode({},s,{fromBox:'margin',toBox:'padding'});
        return [q.p1.x,q.p1.y,q.p2.x,q.p2.y,q.p3.x,q.p3.y,q.p4.x,q.p4.y,
                from.x,from.y,from.z,from.w,back.x,back.y,m.x,m.y].map(Math.round).join();
    })()"#);
    assert_eq!(actual, "76,66,76,146,16,146,16,66,0,19,0,1,4,6,22,10");
}

#[test]
fn geometry_distinguishes_empty_boxes_absent_boxes_and_scrolled_viewports() {
    let (engine,mut page)=load(r#"
        <div style="width:200px;height:80px;position:relative;overflow:scroll">
          <div id=e style="position:absolute;left:20px;top:80px;width:0;height:0"></div>
          <div style="height:300px"></div>
        </div><div id=h style="display:none"></div>"#);
    let actual=eval(&engine,&mut page,r#"(() => {
        const e=document.getElementById('e'), h=document.getElementById('h');
        e.parentNode.scrollTop=30;
        const a=document.convertRectFromNode({x:3,y:7,width:11,height:5},e);
        const b=e.convertQuadFromNode(a,document);
        const error=f=>{try {f();} catch(err) {return err.name;}};
        return [e.getBoxQuads().length,h.getBoxQuads().length,
                a.p1.x,a.p1.y,a.p3.x,a.p3.y,b.p1.x,b.p1.y,b.p3.x,b.p3.y,
                error(()=>h.convertPointFromNode({},e)),error(()=>e.convertPointFromNode({},h)),
                error(()=>e.getBoxQuads({box:'ink'})),error(()=>e.convertQuadFromNode({},{}))].join();
    })()"#);
    assert_eq!(actual,"1,0,23,57,34,62,3,7,14,12,NotFoundError,NotFoundError,TypeError,TypeError");
}

#[test]
fn geometry_of_skipped_contents_agrees_between_rects_and_quads() {
    // Geometry queries lay skipped contents out (CSS Contain 2 §4).
    let (engine,mut page)=load(r#"
      <div style="content-visibility:hidden;position:absolute;left:10px;top:20px">
        <div id=a style="width:60px;height:12px"></div>
      </div>
      <div style="content-visibility:hidden;position:absolute;left:3px;top:9px">
        <div id=b style="width:8px;height:10px"></div>
      </div>"#);
    let result=eval(&engine,&mut page,r#"(() => {
        const a=document.getElementById('a'), b=document.getElementById('b');
        const before=a.getClientRects().length;
        const first=a.getBoxQuads({relativeTo:b})[0];
        const after=a.getClientRects().length;
        a.style.width='30px';
        const second=a.getBoxQuads({relativeTo:b})[0];
        return [before,first.p1.x,first.p1.y,first.p3.x,first.p3.y,after,
                second.p3.x,second.p3.y,a.getClientRects().length,b.getClientRects().length].join();
    })()"#);
    assert_eq!(result, "1,7,11,67,23,1,37,23,1,1");
}

#[test]
fn nested_transforms_bound_the_corners_only_after_composition() {
    let (engine,mut page)=load(r#"
        <div style="position:absolute;left:30px;top:40px;transform-origin:0 0;transform:rotate(30deg)">
          <div id=t style="width:80px;height:20px;transform-origin:0 0;transform:rotate(-30deg)"></div>
        </div>"#);
    let result=eval(&engine,&mut page,r#"(() => {
        const t=document.getElementById('t');
        const rect=t.getBoundingClientRect(), q=t.getBoxQuads()[0];
        return [rect.x,rect.y,rect.width,rect.height,q.p1.x,q.p1.y,q.p3.x,q.p3.y].map(Math.round).join();
    })()"#);
    assert_eq!(result, "30,40,80,20,30,40,110,60");
}

#[test]
fn geometry_of_an_svg_shape_starts_at_its_own_transformed_bounds() {
    let (engine,mut page)=load(r#"
        <svg style="position:absolute;left:24px;top:32px" width="160" height="100">
          <rect id=r x="4" y="6" width="30" height="14" transform="translate(8 3)"/>
          <defs><rect id=h width="10" height="10"/></defs>
        </svg>"#);
    let result=eval(&engine,&mut page,r#"(() => {
        const r=document.getElementById('r'), h=document.getElementById('h');
        const q=r.getBoxQuads()[0];
        const p=document.convertPointFromNode({x:1,y:2}, r);
        const b=r.convertPointFromNode(p, document);
        return [q.p1.x,q.p1.y,q.p3.x,q.p3.y,p.x,p.y,b.x,b.y,h.getBoxQuads().length].map(Math.round).join();
    })()"#);
    assert_eq!(result, "36,41,66,55,37,43,1,2,0");
}

#[test]
fn offsets_of_children_use_the_first_inline_edge_or_the_atomic_padding_edge() {
    let (engine, mut page) = load(r#"
        <style>
          #stage { position:absolute; left:37px; top:19px; transform:scale(1.75); transform-origin:0 0 }
          .cb { position:relative; border:7px solid; padding:4px; }
          i { position:absolute; left:0; top:0; width:4px; height:4px; }
        </style>
        <div id=stage>
          <div class=cb><i></i></div><span class=cb style="display:inline-block"><i></i></span>
          <span class=cb>AB<i></i></span>
          <div dir=rtl><span class=cb>AB<i></i></span></div>
        </div>"#);
    let result = eval(&engine, &mut page, r#"Array.from(document.querySelectorAll('i'),
        e=>[e.offsetParent===e.parentElement,e.offsetLeft,e.offsetTop].join()).join('|')"#);
    assert_eq!(result, "true,0,0|true,0,0|true,7,7|true,7,7");
}

#[test]
fn offsets_follow_actual_containing_blocks_and_changes_in_effective_zoom() {
    let (engine, mut page) = load(r#"
        <div id=outer style="position:relative">
          <div id=p style="perspective:100px"><div id=a></div></div>
          <div id=c style="contain:paint"><div id=b></div></div>
          <div id=m><div id=z style="zoom:2"></div></div>
          <div style="display:none"><div id=n></div></div>
        </div>"#);
    let result = eval(&engine, &mut page, r#"(() => {
        const ids=['a','b','z','n'];
        const read=()=>ids.map(id=>document.getElementById(id).offsetParent?.id||'-').join();
        const initial=read();
        document.getElementById('p').style.perspective='none';
        document.getElementById('c').style.contain='none';
        document.getElementById('z').style.zoom='1';
        document.getElementById('n').parentNode.style.display='block';
        return initial+'|'+read();
    })()"#);
    assert_eq!(result, "p,c,m,-|outer,outer,outer,outer");
}

#[test]
fn offsets_of_viewport_fixed_elements_stay_parentless_across_a_zoom_change() {
    let (engine, mut page) = load(r#"
        <div id=outer style="transform:translateX(20px)">
          <div id=middle><div id=fixed style="position:fixed;zoom:2"></div></div>
        </div>"#);
    let result = eval(&engine, &mut page, r#"(() => {
        const f=document.getElementById('fixed'), first=f.offsetParent.id;
        document.getElementById('outer').style.transform='none';
        return [first, f.offsetParent===null].join();
    })()"#);
    assert_eq!(result, "middle,true");
}

#[test]
fn empty_inline_boxes_keep_an_offset_parent_even_on_an_omitted_line() {
    let (engine, mut page) = load(r#"
        <table><tr><td id=cell><span id=empty></span></td></tr></table>
        <div id=holder style="position:relative">
          <span id=ordinary></span><span id=contents style="display:contents"></span>
          <span style="display:none"><span id=hidden></span></span>
        </div>"#);
    let result = eval(&engine, &mut page, r#"(() => {
        const ids=['empty','ordinary','contents','hidden'];
        return ids.map(id=>document.getElementById(id).offsetParent?.id||'-').join();
    })()"#);
    assert_eq!(result, "cell,holder,-,-");
}

#[test]
fn offsets_of_empty_inlines_follow_the_line_even_after_spaces_collapse() {
    let (engine, mut page) = load(r#"
        <div id=stage style="position:relative;padding:16px;width:160px;height:120px;font:16px/20px monospace">
          before<br>left<span id=empty></span><span id=ref>right</span><span id=tail> </span>
        </div>"#);
    let result = eval(&engine, &mut page, r#"(() => {
        const box=document.getElementById('stage'), e=document.getElementById('empty');
        const text=document.getElementById('ref'), tail=document.getElementById('tail');
        const values=[];
        for (const mode of ['horizontal-tb','vertical-lr','vertical-rl']) {
          box.style.writingMode=mode;
          const horizontal=mode==='horizontal-tb';
          const r=e.getClientRects()[0], t=tail.getClientRects()[0];
          values.push(e.offsetLeft===text.offsetLeft && e.offsetTop===text.offsetTop &&
              (horizontal ? r.width===0 && r.height>0 && t.width===0 : r.height===0 && r.width>0 && t.height===0) &&
              tail.offsetLeft===text.offsetLeft+(horizontal?text.offsetWidth:0) &&
              tail.offsetTop===text.offsetTop+(horizontal?0:text.offsetHeight));
        }
        return values.join();
    })()"#);
    assert_eq!(result, "true,true,true");
}

#[test]
fn empty_inline_boxes_move_with_embedded_latin_runs_in_rtl_lines() {
    let (engine, mut page) = load(r#"
        <div id=stage dir=rtl style="position:relative;padding:16px;width:180px;height:140px;font:16px/20px monospace">
          before<br>left<span id=empty></span><span id=ref>ok</span><span id=next></span><span id=end>x</span>
        </div>"#);
    let result = eval(&engine, &mut page, r#"(() => {
        const ids=['empty','ref','next','end'].map(id=>document.getElementById(id));
        const values=[];
        for (const mode of ['horizontal-tb','vertical-lr','vertical-rl']) {
          document.getElementById('stage').style.writingMode=mode;
          const [a,b,c,d]=ids.map(e=>e.getBoundingClientRect());
          values.push(Math.abs(a.x-b.x)<0.01 && Math.abs(a.y-b.y)<0.01 &&
                      Math.abs(c.x-d.x)<0.01 && Math.abs(c.y-d.y)<0.01);
        }
        return values.join();
    })()"#);
    assert_eq!(result, "true,true,true");
}

#[test]
fn opacity_filters_keep_their_own_computed_value_and_containing_block() {
    for decl in ["opacity:.8;filter:opacity(50%)", "filter:opacity(.5);opacity:.8"] {
        let (engine, mut page) = load(&format!(r#"
            <div style="width:60px;height:40px;margin-left:20px;{decl}">
              <div id=child style="position:fixed;left:8px;top:0;width:10px;height:10px"></div>
            </div>"#));
        let result = eval(&engine, &mut page, r#"(() => {
            const c = document.getElementById('child'), p = c.parentNode;
            function read() {
                const s = getComputedStyle(p);
                return [s.opacity, s.filter, c.offsetParent === p, c.getBoundingClientRect().left].join();
            }
            const a = read();
            p.style.filter = 'opacity(1)';
            const b = read();
            p.style.filter = 'none';
            return [a, b, read()].join('|');
        })()"#);
        assert_eq!(result, "0.8,opacity(0.5),true,28|0.8,opacity(1),true,28|0.8,none,false,8", "{decl}");
    }
}

#[test]
fn opacity_filters_use_a_single_opacity_group_in_both_declaration_orders() {
    use rabbithole_engine::{gfx::Canvas, layout::DisplayItem};
    fn paint(decl: &str) -> Vec<u32> {
        let (engine, page) = load(&format!(r#"
            <style>html {{ background:white }} .test {{ background:red; {decl} }}</style>
            <div class=test style="width:50px;height:20px">
              <div style="width:25px;height:20px;background:blue"></div>
            </div>
            <span class=test>XX</span>"#));
        assert!(!page.display_list.items.iter().any(|i| matches!(i, DisplayItem::Filtered { .. })));
        let mut canvas = Canvas::new(80, 48);
        engine.render(&page, &mut canvas, 0.0, 0.0);
        canvas.data
    }
    let reference = paint("opacity:.4");
    assert_ne!(reference[3], reference[35]);
    for decl in ["opacity:.8;filter:opacity(.5)", "filter:opacity(.5);opacity:.8", "filter:opacity(.8) opacity(.5)"] {
        let actual = paint(decl);
        assert_eq!(actual.iter().zip(&reference).filter(|(p, q)| p != q).count(), 0, "{decl}");
    }
}

#[test]
fn opacity_filters_are_applied_once_to_tables_with_captions_and_to_the_canvas() {
    fn render(target: &str, rule: &str) -> Vec<u32> {
        let (engine, page) = load(&format!(r#"
            <style>
              html {{ background:yellow }}
              table {{ border-spacing:0; background:red }}
              caption {{ background:blue; height:12px }}
              {target} {{ {rule} }}
            </style>
            <table><caption></caption><tr><td style="width:60px;height:20px"></td></tr></table>"#));
        let mut canvas = rabbithole_engine::gfx::Canvas::new(80, 48);
        engine.render(&page, &mut canvas, 0.0, 0.0);
        canvas.data
    }
    for target in ["html", "table"] {
        let reference = render(target, "opacity:.5");
        assert_ne!(reference[3], reference[80 * 20 + 3]);
        let actual = render(target, "filter:opacity(.5)");
        assert_eq!(actual.iter().zip(&reference).filter(|(p, q)| p != q).count(), 0, "{target}");
    }
}

#[test]
fn opacity_filters_preserve_hits_and_mixed_filter_order() {
    use rabbithole_engine::layout::DisplayItem;
    let (engine, mut page) = load(r#"
        <div id=hit style="background:red;width:30px;height:30px;filter:opacity(0)"></div>
        <div style="background:blue;width:30px;height:30px;filter:opacity(.5) blur(2px)"></div>"#);
    assert_eq!(eval(&engine, &mut page, "document.elementFromPoint(10,10).id"), "hit");
    assert_eq!(page.display_list.items.iter().filter(|i| matches!(i, DisplayItem::Filtered { filters, .. } if filters.len() == 2)).count(), 1);
}

#[test]
fn root_filter_does_not_capture_fixed_or_absolute_descendants() {
    let (engine, mut page) = load(r#"
        <style>
          html { margin:20px; border:3px solid transparent; filter:opacity(50%) }
          div { position:fixed; left:8px; top:10px; width:12px; height:12px }
        </style>
        <div id=fixed></div><div id=abs style="position:absolute"></div>"#);
    let result = eval(&engine, &mut page, r#"(() => {
        const f=document.getElementById('fixed'), a=document.getElementById('abs');
        const read=()=>[f.offsetParent===null, f.getBoundingClientRect().left, a.getBoundingClientRect().left].join();
        const before=read();
        document.documentElement.style.transform='translateX(10px)';
        return before+'|'+(f.offsetParent===document.documentElement);
    })()"#);
    assert_eq!(result, "true,8,8|true");
}

#[test]
fn changing_a_relative_offset_does_not_clamp_the_scroll_past_a_flow_margin() {
    let (engine, mut page) = load(r#"
      <style>
        #s { width: 300px; height: 500px; overflow: scroll }
        #first { height: 200px }
        #last { position: relative; top: 0; width: 200px; height: 200px; margin-bottom: 500px }
      </style>
      <div id=s><div id=first></div><div id=last></div></div>
    "#);
    let result = eval(&engine, &mut page, r#"
        (() => {
          s.scrollTop = 200;
          const values = [s.scrollHeight, s.scrollTop];
          last.style.top = '10px';
          first.style.height = '300px';
          values.push(s.scrollTop, s.scrollHeight);
          last.style.top = '-10px';
          values.push(s.scrollHeight, s.scrollTop);
          last.style.marginBottom = '0px';
          values.push(s.scrollHeight, s.scrollTop);
          return values.join('/');
        })()
    "#);
    assert_eq!(result, "900/200/200/1000/1000/200/500/0");
}

/// The font of a list none of whose names exists follows its generic family,
/// also after the same names were used with another one.
#[test]
fn lists_with_the_same_unknown_names_keep_their_own_generic_family() {
    let (engine, mut page) = load(r#"
      <span id=a style="font-family:Unknown">Hamburgefonstiv</span><br>
      <span id=b style="font-family:Unknown,serif">Hamburgefonstiv</span><br>
      <span id=c style="font-family:serif">Hamburgefonstiv</span>
    "#);
    let got = eval(&engine, &mut page, "((w)=>[w('a')!==w('b'),w('b')===w('c')].join())(id=>document.getElementById(id).getBoundingClientRect().width)");
    assert_eq!(got, "true,true");
}

#[test]
fn a_block_level_picture_splits_the_inline_around_it() {
    // As every product card: `a > img { display: block }`, through a <picture> too.
    let block = "style='display:block;width:100px;height:80px'";
    for (inner, name) in [(format!("<canvas {block}></canvas>"), "canvas"), (format!("<video {block}></video>"), "video"), (format!("<svg {block}></svg>"), "svg"), (format!("<div {block}></div>"), "div")] {
        let (engine, mut page) = load(&format!(
            "<!doctype html><body style='margin:0;font:16px/20px sans-serif'><div id=x1><a>{inner}</a></div><div id=x2><a> <span>{inner}</span> </a></div><div id=x3><a>{inner}</a>text</div>\
             <div id=x4><a style='position:relative;top:5px'>{inner}</a></div>"));
        let result = eval(&engine, &mut page, r#"
          [1, 2, 3, 4].map(i => {
            const d = document.getElementById('x' + i), a = d.querySelector('a').getBoundingClientRect(), top = d.getBoundingClientRect().top;
            return [d.offsetHeight, a.top - top, a.height, d.querySelector('a').getClientRects().length > 0].join();
          }).join(' ')
        "#);
        assert_eq!(result, "80,0,80,true 80,0,80,true 100,0,80,true 80,5,80,true", "{name}");
    }
}

#[test]
fn a_picture_inside_a_link_is_laid_out_again_when_its_display_changes() {
    let (engine, mut page) = load("<!doctype html><body style='margin:0;font:16px/20px sans-serif'><div id=d><a><canvas id=c style='width:100px;height:80px;vertical-align:top'></canvas></a>text</div>");
    let result = eval(&engine, &mut page, r#"
      const c = document.getElementById('c'), d = document.getElementById('d'), out = [d.offsetHeight];
      for (const v of ['block', 'inline', 'block', 'none', 'block']) { c.style.display = v; out.push(d.offsetHeight); }
      c.style.height = '50px'; out.push(d.offsetHeight);
      out.join()
    "#);
    assert_eq!(result, "80,100,80,100,20,100,70");
}
