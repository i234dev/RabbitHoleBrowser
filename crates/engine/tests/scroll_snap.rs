//! Scroll snapping of scrolls made by script and the re-snap after layout.
use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(body: &str) -> (Engine, Page) {
    let mut engine = Engine::new_bundled_fonts_only();
    // (No images, nor the page's icon: while a request is under way it looks for
    // its answer every 25 ms, and these tests count ticks.)
    engine.loader.load_images = false;
    let page = engine.load_html(
        &format!("<!doctype html><style>html,body{{margin:0;padding:0}}</style>{body}"),
        Url::parse("https://example.test/snap").unwrap(),
        Viewport { width: 800., height: 600. },
    );
    (engine, page)
}

fn eval(engine: &Engine, page: &mut Page, script: &str) -> String {
    engine.eval_in_page(page, script).trim_matches(|c| c == '\'' || c == '"').to_string()
}

const SLIDES: &str = r#"
    <div id=port style="width:300px;height:100px;overflow:auto;display:flex;scroll-snap-type:x mandatory;scroll-padding:0 0 0 20px">
        <div style="flex:none;width:300px;scroll-snap-align:start;scroll-margin-left:20px"></div>
        <div style="flex:none;width:300px;scroll-snap-align:start;scroll-margin-left:20px"></div>
        <div style="flex:none;width:300px;scroll-snap-align:start;scroll-margin-left:20px"></div>
    </div>"#;

#[test]
fn script_scrolls_land_on_snap_positions() {
    let (engine, mut page) = load(SLIDES);
    // Padding and margin both pull the snap position back by 20: 0 (clamped), 260 and 560.
    let result = eval(&engine, &mut page, r#"
        const port = document.getElementById('port');
        const at = x => { port.scrollTo(x, 0); return port.scrollLeft; };
        [at(100), at(200), at(460), at(5000)].join(',')
    "#);
    assert_eq!(result, "0,260,560,600");
}

#[test]
fn without_a_snap_type_scrolls_stay_where_they_are() {
    let (engine, mut page) = load(&SLIDES.replace("scroll-snap-type:x mandatory;", ""));
    let result = eval(&engine, &mut page, "const p = document.getElementById('port'); p.scrollLeft = 123; String(p.scrollLeft)");
    assert_eq!(result, "123");
}

#[test]
fn the_viewport_snaps_too() {
    let (engine, mut page) = load(r#"
        <style>html{scroll-snap-type:y mandatory} section{height:600px;scroll-snap-align:start}</style>
        <section></section><section></section><section></section>"#);
    let result = eval(&engine, &mut page, "window.scrollTo(0, 800); String(window.scrollY)");
    assert_eq!(result, "600");
}

#[test]
fn viewport_scroll_into_view_uses_root_padding_and_the_target_scroll_area() {
    let (engine, mut page) = load(r#"
        <style>
          html { scroll-padding:10% 12.5% 15% 5% }
          body { scroll-padding:90px }
          #a { position:absolute;left:1300px;top:1050px;width:50px;height:80px;
               scroll-margin:20px 30px 40px -10px }
        </style>
        <div style="width:2500px;height:2000px"></div><div id=a></div>"#);
    let at = eval(&engine, &mut page, r#"(() => {
        const a = document.getElementById('a');
        return ['nearest','start','nearest','center','end'].map(v => {
            a.scrollIntoView({block:v,inline:v});
            return [scrollX,scrollY].join();
        }).join('|');
    })()"#);
    assert_eq!(at, "680,660|1270,970|1270,970|975,815|680,660");
}

#[test]
fn viewport_scroll_into_view_starts_an_oversized_area_at_the_requested_edge() {
    let (engine, mut page) = load(r#"
        <style>
          html { scroll-snap-type:block mandatory; scroll-padding:25%; overflow:hidden }
          #a { margin-bottom:120vh; height:24px; scroll-margin:25vh; scroll-snap-align:start }
        </style>
        <div style="height:180vh"></div><div id=a></div>"#);
    let at = eval(&engine, &mut page, r#"(() => {
        const a = document.getElementById('a');
        return ['start','nearest','center','end'].map(block => {
            a.scrollIntoView({block});
            return scrollY;
        }).join();
    })()"#);
    assert_eq!(at, "780,780,792,804");
}

#[test]
fn a_mandatory_container_snaps_again_when_its_slides_move() {
    let (engine, mut page) = load(r#"
        <style>#port{width:300px;height:100px;overflow:auto;scroll-snap-type:y mandatory} .s{height:100px;scroll-snap-align:start}</style>
        <div id=port><div class=s></div><div class=s></div><div class=s></div></div>"#);
    let result = eval(&engine, &mut page, r#"
        const p = document.getElementById('port');
        p.scrollTop = 100;
        const before = p.scrollTop;
        for (const s of document.querySelectorAll('.s')) s.style.height = '80px';
        p.offsetHeight;
        String(before)
    "#);
    assert_eq!(result, "100");
    // The re-snap happens when the frame is produced, not inside the script.
    engine.flush_display_list(&mut page);
    assert_eq!(eval(&engine, &mut page, "String(document.getElementById('port').scrollTop)"), "80");
}

#[test]
fn a_re_snap_that_lays_out_again_does_not_recurse() {
    let (engine, mut page) = load(r#"
        <style>div{position:absolute;margin:0} #sc{width:400px;height:350px;overflow:scroll;scroll-snap-type:both mandatory} #space{width:1000px;height:1000px} #t{width:200px;height:200px;left:300px;top:300px}</style>
        <div id=sc><div id=space></div><div id=t></div></div>"#);
    eval(&engine, &mut page, "sc.style.writingMode='vertical-rl'; t.style.scrollSnapAlign='end start'; t.style.left='-315px'; 1");
    engine.flush_display_list(&mut page);
    eval(&engine, &mut page, "sc.scrollTo(-500, 0); 1");
    engine.flush_display_list(&mut page);
}

#[test]
fn writing_mode_wrappers_snap_to_physical_margin_and_padding_edges() {
    for (mode, expected) in [
        ("horizontal-tb", "8,2,16,32"),
        ("vertical-lr", "8,2,16,32"),
        ("vertical-rl", "20,2,4,32"),
        ("sideways-lr", "8,28,16,6"),
    ] {
        let (engine, mut page) = load(&format!(r#"
            <style>
              #p {{ width:53px;height:61px;overflow:hidden;border:solid;border-width:2px 3px 4px 5px;
                     writing-mode:{mode};scroll-padding:1px 2px 3px 4px }}
              #area {{ width:200px;height:200px }}
              #a {{ margin:7px 8px 9px 10px;width:29px;height:27px;
                     scroll-snap-align:start;scroll-margin:1px 2px 3px 4px }}
            </style><div id=p><div id=area><div id=a></div></div></div>"#));
        eval(&engine, &mut page, "document.getElementById('p').style.scrollSnapType='both mandatory'");
        engine.flush_display_list(&mut page);
        let edges = eval(&engine, &mut page, r#"(() => {
            const p=document.getElementById('p').getBoundingClientRect();
            const r=document.getElementById('a').getBoundingClientRect();
            return [r.left-p.left-5,r.top-p.top-2,p.right-3-r.right,p.bottom-4-r.bottom].join();
        })()"#);
        assert_eq!(edges, expected, "{mode}");
    }
}

#[test]
fn oversized_areas_choose_their_own_start_only_along_the_oversized_axis() {
    let (engine, mut page) = load(r#"
        <div id=p style="position:relative;width:60px;height:60px;overflow:hidden">
          <div style="width:300px;height:300px"></div>
          <div style="position:absolute;left:100px;top:80px;width:80px;height:20px;
                      writing-mode:vertical-rl;direction:rtl;scroll-snap-align:start"></div>
        </div>"#);
    eval(&engine, &mut page, "document.getElementById('p').style.scrollSnapType='both mandatory'");
    engine.flush_display_list(&mut page);
    let at = eval(&engine, &mut page, r#"(() => {
        const p=document.getElementById('p');
        const read=()=>[p.scrollLeft,p.scrollTop].join();
        const initial=read();
        const moves=[39,40,95,110,180].map(x=>{p.scrollTo(x,0);return read()});
        return [initial,...moves].join('|');
    })()"#);
    assert_eq!(at, "120,80|120,80|100,80|100,80|110,80|120,80");
}

#[test]
fn snapping_uses_the_port_sweep_and_ignores_off_axis_targets() {
    // At 60 the target touches the requested port. Moving it a pixel
    // further removes it from the path of a horizontal-only scroll.
    for (snap, y, pad, margin, expected) in [
        ("x", 60, 0, 0, "100,100,110,120"),
        ("x", 61, 0, 0, "0,40,110,200"),
        ("x", 60, 5, 0, "0,40,110,200"),
        ("x", 60, 5, 5, "100,100,110,120"),
        ("both", 60, 0, 0, "100,100,110,120"),
        ("both", 61, 0, 0, "120,100,110,120"),
    ] {
        let (engine, mut page) = load(&format!(r#"
            <div id=p style="position:relative;width:60px;height:60px;overflow:hidden;
                              scroll-snap-type:{snap} mandatory;scroll-padding-bottom:{pad}px">
              <div style="width:700px;height:300px"></div>
              <div style="position:absolute;left:100px;top:{y}px;width:80px;height:20px;
                          scroll-snap-align:end;scroll-margin-top:{margin}px"></div>
            </div>"#));
        let at = eval(&engine, &mut page, r#"(() => {
            const p=document.getElementById('p');
            return [0,40,110,200].map(x => { p.scrollTo(x, 0); return p.scrollLeft }).join();
        })()"#);
        assert_eq!(at, expected, "{snap} {y} pad={pad} margin={margin}");
    }
}

#[test]
fn an_area_without_cross_axis_alignment_must_already_be_visible() {
    for (y, expected) in [(60, "100,0"), (61, "20,0")] {
        let (engine, mut page) = load(&format!(r#"
            <div id=p style="position:relative;width:60px;height:60px;overflow:hidden;scroll-snap-type:both mandatory">
              <div style="width:700px;height:300px"></div>
              <div style="position:absolute;left:100px;top:{y}px;width:40px;height:20px;scroll-snap-align:none start"></div>
            </div>"#));
        let at = eval(&engine, &mut page, "const p=document.getElementById('p'); p.scrollTo(20,0); [p.scrollLeft,p.scrollTop].join()");
        assert_eq!(at, expected);
    }
}

#[test]
fn signed_scroll_offsets_move_content_in_physical_axes_and_survive_layout() {
    for (mode, rtl, x, y) in [
        ("horizontal-tb", false, 1, 1), ("horizontal-tb", true, -1, 1),
        ("vertical-lr", false, 1, 1), ("vertical-lr", true, 1, -1),
        ("vertical-rl", false, -1, 1), ("vertical-rl", true, -1, -1),
        ("sideways-lr", false, 1, -1), ("sideways-lr", true, 1, 1),
    ] {
        let dir = if rtl { "rtl" } else { "ltr" };
        let (engine, mut page) = load(&format!(r#"
            <div id=p style="overflow:hidden;width:90px;height:70px;writing-mode:{mode};direction:{dir}">
              <div id=a style="width:250px;height:190px"></div>
            </div>"#));
        let result = eval(&engine, &mut page, &format!(r#"(() => {{
            const p=document.getElementById('p'), a=document.getElementById('a'), x={x}, y={y};
            const origin=()=>Object.is(p.scrollLeft,0)&&Object.is(p.scrollTop,0);
            const initiallyZero=origin();
            const before=a.getBoundingClientRect();
            p.scrollLeft=x*61;
            p.scrollTop=y*47;
            const r=a.getBoundingClientRect();
            const motion=[r.x===before.x-x*61, r.y===before.y-y*47];
            p.style.border='3px solid';
            const after=[p.scrollLeft===x*61, p.scrollTop===y*47];
            p.scrollBy(x*13,y*11);
            const more=[p.scrollLeft===x*74, p.scrollTop===y*58];
            p.scrollTo(x*1000,y*1000);
            const limits=[p.scrollLeft===x*160, p.scrollTop===y*120, p.scrollWidth, p.scrollHeight];
            p.scrollTo(-x*10,-y*10);
            return [...motion,...after,...more,...limits,initiallyZero,origin()].join();
        }})()"#));
        assert_eq!(result, "true,true,true,true,true,true,true,true,250,190,true,true", "{mode}/{dir}");
    }
}

#[test]
fn signed_scroll_into_view_reaches_the_left_edge_and_obeys_zoom_and_clip() {
    for style in ["direction:rtl", "writing-mode:vertical-rl"] {
        let (engine, mut page) = load(&format!(r#"
            <div id=p style="overflow:hidden;width:100px;height:50px;zoom:2;{style}">
              <div style="width:300px;height:50px;position:relative">
                <div id=t style="position:absolute;left:0;top:0;width:30px;height:20px"></div>
              </div>
            </div>"#));
        let result = eval(&engine, &mut page, r#"(() => {
            const p=document.getElementById('p'), t=document.getElementById('t');
            t.scrollIntoView({block:'end',inline:'end'});
            const reached=[p.scrollLeft,p.scrollTop,t.getBoundingClientRect().left===p.getBoundingClientRect().left];
            p.style.overflow='clip';
            p.scrollTo(-200,0);
            return [...reached,p.scrollLeft,p.scrollTop].join();
        })()"#);
        assert_eq!(result, "-200,0,true,0,0", "{style}");
    }
}

#[test]
fn signed_scroll_ranges_use_reversed_flex_flow_and_start_the_timeline_at_zero() {
    use rabbithole_engine::timelines::{self, Axis, Scroller};
    for (direction, axis, offset) in [
        ("row-reverse", Axis::X, (-60., 0.)),
        ("column-reverse", Axis::Y, (0., -60.)),
    ] {
        let (engine, mut page) = load(&format!(r#"
            <div id=p style="display:flex;flex-direction:{direction};overflow:auto;width:80px;height:80px">
              <div style="flex:none;width:200px;height:200px"></div>
            </div>"#));
        let port = page.doc.element_by_id("p").unwrap();
        let progress = |page: &Page| timelines::scroll_state(page, Scroller::Node(port), axis).unwrap().progress();
        assert_eq!(progress(&page), Some(0.), "{direction}");
        assert!(engine.set_element_scroll(&mut page, port, offset.0, offset.1), "{direction}");
        assert_eq!(engine.element_scroll(&page, port).unwrap().0, offset);
        assert_eq!(progress(&page), Some(0.5), "{direction}");
        assert!(engine.set_element_scroll(&mut page, port, -1000., -1000.), "{direction}");
        assert_eq!(progress(&page), Some(1.), "{direction}");
    }
}

#[test]
fn signed_scroll_state_reports_physical_edges_of_a_turned_container() {
    let (engine, mut page) = load(r#"
        <style>
          #p { writing-mode:vertical-rl; overflow:auto; width:80px; height:100px; container-type:scroll-state }
          #a { width:240px; height:100px; --left:no; --right:no }
          @container scroll-state(scrollable: left) { #a { --left:yes } }
          @container scroll-state(scrollable: right) { #a { --right:yes } }
        </style>
        <div id=p><div id=a></div></div>"#);
    let read = r#"(() => {
        const s=getComputedStyle(document.getElementById('a'));
        return ['--left','--right'].map(k=>s.getPropertyValue(k).trim()).join();
    })()"#;
    assert_eq!(eval(&engine, &mut page, read), "yes,no");
    let p = page.doc.element_by_id("p").unwrap();
    assert!(engine.set_element_scroll(&mut page, p, -80., 0.));
    assert_eq!(eval(&engine, &mut page, read), "yes,yes");
    assert!(engine.set_element_scroll(&mut page, p, -160., 0.));
    assert_eq!(eval(&engine, &mut page, read), "no,yes");
}

#[test]
fn clipping_one_scroll_axis_blocks_script_offsets_without_shrinking_the_area() {
    for (mode, rtl, x, y) in [
        ("horizontal-tb", false, 1, 1), ("horizontal-tb", true, -1, 1),
        ("vertical-lr", false, 1, 1), ("vertical-lr", true, 1, -1),
        ("vertical-rl", false, -1, 1), ("vertical-rl", true, -1, -1),
        ("sideways-lr", false, 1, -1), ("sideways-lr", true, 1, 1),
    ] {
        let dir = if rtl { "rtl" } else { "ltr" };
        let (engine, mut page) = load(&format!(r#"
            <div id=p style="width:100px;height:80px;writing-mode:{mode};direction:{dir};overflow:clip scroll">
              <div style="width:300px;height:270px"></div>
            </div>"#));
        let result = eval(&engine, &mut page, &format!(r#"(() => {{
            const p=document.getElementById('p');
            const position=()=>[p.scrollLeft*{x},p.scrollTop*{y}].join();
            const check=()=>{{
                p.scrollTo(40*{x},50*{y});
                const a=position();
                p.scrollBy(20*{x},20*{y});
                const b=position();
                p.scrollLeft=300*{x};
                p.scrollTop=300*{y};
                return [a,b,position(),p.scrollWidth,p.scrollHeight].join('|');
            }};
            const one=check();
            p.style.overflow='hidden clip';
            const changed=position(), two=check();
            p.style.overflow='auto hidden';
            return [one,changed,two,check()].join('/');
        }})()"#));
        assert_eq!(result, "0,50|0,70|0,190|300|270/0,0/40,0|60,0|200,0|300|270/40,50|60,70|200,190|300|270", "{mode}/{dir}");
    }
}

#[test]
fn clipping_one_axis_still_allows_scroll_into_view_and_snap_on_the_other() {
    for zoom in [1, 2] {
        let (engine, mut page) = load(&format!(r#"
            <div id=p style="zoom:{zoom};width:100px;height:80px;overflow:clip hidden;scroll-snap-type:both mandatory">
              <div style="position:relative;width:300px;height:270px">
                <div id=a style="position:absolute;left:120px;top:130px;width:30px;height:30px;scroll-snap-align:start"></div>
              </div>
            </div>"#));
        let got = eval(&engine, &mut page, r#"(() => {
            const a=document.getElementById('a'), p=document.getElementById('p');
            a.scrollIntoView({block:'start',inline:'start'});
            return [p.scrollLeft,p.scrollTop,p.scrollWidth,p.scrollHeight].join();
        })()"#);
        assert_eq!(got, "0,130,300,270", "zoom {zoom}");
    }
}

#[test]
fn scroll_into_view_combines_physical_scroll_margins_and_percentage_insets() {
    for zoom in [1, 2] {
        let (engine, mut page) = load(&format!(r#"
            <div id=p style="zoom:{zoom};width:200px;height:120px;overflow:hidden;
                 border:solid 3px;scroll-padding:10% 12px 10px 5%">
              <div style="width:500px;height:400px;position:relative">
                <div id=t style="position:absolute;left:230px;top:170px;width:60px;height:40px;
                     scroll-margin:7px 11px 13px 9px"></div>
              </div>
            </div>"#));
        let result = eval(&engine, &mut page, r#"(() => {
            const p=document.getElementById('p'), t=document.getElementById('t');
            const to=how=>{
                t.scrollIntoView({block:how,inline:how});
                return [p.scrollLeft,p.scrollTop].join();
            };
            const ends=[to('nearest'),to('start'),to('end'),to('center'),to('nearest')];
            t.style.scrollMarginLeft='-4px';
            ends.push(to('start'));
            t.style.scrollMargin='0';
            p.style.scrollPadding='auto';
            ends.push(to('start'));
            return ends.join('|');
        })()"#);
        assert_eq!(result, "113,113|211,151|113,113|162,132|162,132|224,151|230,170", "zoom={zoom}");
    }
}

#[test]
fn scroll_into_view_uses_physical_insets_even_when_both_axes_are_reversed() {
    let (engine, mut page) = load(r#"
        <div id=p style="width:200px;height:120px;overflow:hidden;writing-mode:vertical-rl;
             direction:rtl;border:solid 3px;scroll-padding:10% 12px 10px 5%">
          <div style="width:500px;height:400px;position:relative">
            <div id=t style="position:absolute;right:230px;bottom:170px;width:60px;height:40px;
                 scroll-margin:7px 11px 13px 9px"></div>
          </div>
        </div>"#);
    let result = eval(&engine, &mut page, r#"(() => {
        const p=document.getElementById('p'), t=document.getElementById('t');
        return ['start','end'].map(how=>{
            t.scrollIntoView({block:how,inline:how});
            return [p.scrollLeft,p.scrollTop].join();
        }).join('|');
    })()"#);
    assert_eq!(result, "-207,-147|-109,-109");
}

#[test]
fn nearest_stops_only_at_real_scroll_containers_even_without_overflow() {
    for (style, nearest, all) in [
        ("overflow:auto", "0,120,150", "150,120,0"),
        ("overflow:hidden", "0,120,150", "150,120,0"),
        ("overflow:clip", "270,0,0", "270,0,0"),
        ("overflow:visible", "270,0,0", "270,0,0"),
        ("overflow:hidden;display:contents", "270,0,0", "270,0,0"),
        ("overflow:hidden;display:inline", "270,0,0", "270,0,0"),
        ("overflow:hidden;display:inline-block", "0,120,150", "150,120,0"),
        ("overflow:hidden;height:300px", "0,0,270", "270,0,0"),
    ] {
        let (engine, mut page) = load(&format!(r#"
            <div id=outer style="width:240px;height:80px;overflow:auto;line-height:0">
              <div style="height:150px"></div>
              <div id=inner style="width:180px;height:70px;{style}">
                <div style="height:120px"></div>
                <div id=t style="width:20px;height:16px"></div>
                <div style="height:100px"></div>
              </div>
              <div style="height:400px"></div>
            </div>"#));
        let result = eval(&engine, &mut page, r#"(() => {
            const outer=document.getElementById('outer'), inner=document.getElementById('inner');
            const t=document.getElementById('t');
            return ['nearest','all',undefined].map(container=>{
                outer.scrollTop=inner.scrollTop=0;
                t.scrollIntoView({block:'start',container});
                return [outer.scrollTop,inner.scrollTop,t.getBoundingClientRect().top].join();
            }).join('|');
        })()"#);
        assert_eq!(result, format!("{nearest}|{all}|{all}"), "{style}");
    }
}

#[test]
fn an_invalid_scroll_into_view_container_is_rejected_before_moving_the_target() {
    let (engine, mut page) = load(r#"
        <div id=p style="height:80px;overflow:auto">
          <div style="height:180px"></div><div id=t>target</div>
        </div>"#);
    let at = eval(&engine, &mut page, r#"(() => {
        const t=document.getElementById('t'), order=[];
        try {
            t.scrollIntoView({
                get block(){ order.push('block'); return 'start' },
                get inline(){ order.push('inline'); return 'center' },
                get container(){ order.push('container'); return 'outer' }
            });
        } catch(e) { order.push(e.name) }
        order.push(document.getElementById('p').scrollTop);
        return order.join();
    })()"#);
    assert_eq!(at, "block,container,TypeError,0");
}

#[test]
fn synchronous_reads_see_mandatory_areas_appear_and_disappear() {
    let (engine, mut page) = load(r#"
        <div id=p style="position:relative;width:120px;height:120px;overflow:hidden;scroll-snap-type:both mandatory">
          <div style="width:640px;height:640px"></div>
        </div>"#);
    let at = eval(&engine, &mut page, r#"(() => {
        const p=document.getElementById('p');
        const read=()=>[p.scrollLeft,p.scrollTop].join();
        const add=(x,y)=>{
            const a=document.createElement('div');
            a.style.cssText='position:absolute;width:60px;height:60px;scroll-snap-align:start;left:'+x+'px;top:'+y+'px';
            p.appendChild(a);
            return a;
        };
        const before=read();
        const first=add(100,120);
        const one=read();
        add(300,330);
        first.remove();
        const two=read();
        return [before,one,two,read()].join('|');
    })()"#);
    assert_eq!(at, "0,0|100,120|300,330|300,330");
}

#[test]
fn synchronous_reads_notice_a_change_of_snap_axis_and_reactivation() {
    let (engine, mut page) = load(r#"
        <div id=p style="position:relative;width:120px;height:120px;overflow:auto">
          <div style="width:640px;height:640px"></div>
          <div style="position:absolute;left:100px;top:120px;width:60px;height:60px;scroll-snap-align:start"></div>
        </div>"#);
    let at = eval(&engine, &mut page, r#"(() => {
        const p=document.getElementById('p');
        const to=mode=>{
            p.style.scrollSnapType=mode;
            return [p.scrollLeft,p.scrollTop].join();
        };
        const first=[to('x mandatory'),to('y mandatory'),to('none')];
        p.scrollTo(0,0);
        return [...first,to('y mandatory')].join('|');
    })()"#);
    assert_eq!(at, "100,0|100,120|100,120|0,120");
}

#[test]
fn synchronous_reads_preserve_manual_motion_when_the_snap_positions_are_unchanged() {
    let (engine, mut page) = load(r#"
        <div id=p style="position:relative;width:120px;height:120px;overflow:auto;scroll-snap-type:x mandatory">
          <div style="width:640px;height:640px"></div>
          <div style="position:absolute;left:100px;top:10px;width:60px;height:60px;scroll-snap-align:start"></div>
        </div><div id=other></div>"#);
    engine.flush_display_list(&mut page);
    assert_eq!(eval(&engine, &mut page, "document.getElementById('p').scrollLeft"), "100");
    assert!(engine.scroll_at(&mut page, 20., 20., 12., 0.));
    let at = eval(&engine, &mut page, r#"(() => {
        document.getElementById('other').style.height='90px';
        const p=document.getElementById('p');
        const x=p.scrollLeft;
        for(let i=0;i<20;i++) if (p.scrollLeft!==x) return 'unstable';
        return x;
    })()"#);
    assert_eq!(at, "112");
    engine.flush_display_list(&mut page);
    assert_eq!(eval(&engine, &mut page, "document.getElementById('p').scrollLeft"), "112");
}

#[test]
fn synchronous_reads_do_not_mark_other_containers_as_already_checked() {
    let (engine, mut page) = load(r#"
        <style>
            .port { width:80px;height:80px;overflow:hidden;position:relative }
            .tile { height:20px;scroll-snap-align:start }
            .space { height:300px }
        </style>
        <div class=port id=a><div class=tile></div><div class=space></div></div>
        <div class=port id=b><div class=tile></div><div class=space></div></div>
        <div class=port id=c><div class=tile></div><div class=space></div></div>"#);
    let at = eval(&engine, &mut page, r#"(() => {
        const [a,b,c]=document.querySelectorAll('.port');
        const read=()=>[c.scrollTop,a.scrollTop,b.scrollTop].join();
        [a,b,c].forEach((e,i)=>{
            e.style.scrollSnapType='y mandatory';
            e.firstElementChild.style.marginTop=30*(i+1)+'px';
        });
        const on=read();
        b.style.scrollSnapType='none';
        b.scrollTop=5;
        const off=read();
        b.style.scrollSnapType='y mandatory';
        return [on,off,read()].join('|');
    })()"#);
    assert_eq!(at, "90,30,60|90,30,5|90,30,60");
    engine.flush_display_list(&mut page);
    assert_eq!(eval(&engine, &mut page, "Array.from(document.querySelectorAll('.port'),e=>e.scrollTop).join()"), "30,60,90");
}

#[test]
fn snap_uses_the_transformed_target_and_tracks_compensating_layout_changes() {
    let (engine, mut page) = load(r#"
        <div id=p style="position:relative;width:120px;height:120px;overflow:hidden;scroll-snap-type:both mandatory">
          <div style="width:800px;height:800px"></div>
          <div id=a style="position:absolute;left:100px;top:100px;width:40px;height:40px;scroll-snap-align:start"></div>
        </div>"#);
    let at = eval(&engine, &mut page, r#"(() => {
        const p=document.getElementById('p'), a=document.getElementById('a');
        const read=()=>[p.scrollLeft,p.scrollTop].join();
        const original=read();
        a.style.transform='translate(75px,100px)';
        const transformed=read();
        a.style.top='240px';
        a.style.transform='translate(75px,-40px)';
        const same=read();
        a.style.transform='none';
        return [original,transformed,same,read()].join('|');
    })()"#);
    assert_eq!(at, "100,100|175,200|175,200|100,240");
}

#[test]
fn snap_projects_each_corner_through_ancestors_but_not_the_scroll_box() {
    let (engine, mut page) = load(r#"
        <div id=p style="transform:translate(100px,50px) scale(1.5);transform-origin:0 0;
            position:relative;width:120px;height:120px;overflow:hidden;scroll-snap-type:both mandatory">
          <div style="width:800px;height:800px"></div>
          <div style="position:absolute;left:320px;top:150px;transform-origin:0 0;transform:rotate(90deg)">
            <div style="position:absolute;left:40px;top:30px;width:60px;height:20px;
                scroll-snap-align:start;scroll-margin-left:10px;scroll-margin-top:15px"></div>
          </div>
        </div>"#);
    // Rotation sends the bottom left to (270, 190). Margins apply after
    // projection, in the unscaled coordinates of the scrollport.
    let at = eval(&engine, &mut page, r#"(() => {
        const p=document.getElementById('p');
        p.scrollTo(0,0);
        return [p.scrollLeft,p.scrollTop].map(Math.round).join();
    })()"#);
    assert_eq!(at, "260,175");
}

#[test]
fn snap_uses_perspective_before_flattening_and_skips_a_box_behind_the_eye() {
    let (engine, mut page) = load(r#"
        <div id=p style="position:relative;width:120px;height:120px;overflow:hidden;scroll-snap-type:both mandatory">
          <div style="width:800px;height:800px"></div>
          <div style="position:absolute;left:50px;top:80px;width:500px;height:500px;
               perspective:500px;perspective-origin:0 0">
            <div id=a style="position:absolute;left:100px;top:50px;width:40px;height:30px;
                 transform:translateZ(250px);scroll-snap-align:start"></div>
          </div>
        </div>"#);
    // The projected offsets within the perspective parent are doubled.
    let at = eval(&engine, &mut page, r#"(() => {
        const p=document.getElementById('p'), a=document.getElementById('a');
        const read=()=>[p.scrollLeft,p.scrollTop].map(Math.round).join();
        p.scrollTo(0,0);
        const first=read();
        a.style.transform='translateZ(750px)';
        p.scrollTo(45,55);
        return [first,read()].join('|');
    })()"#);
    assert_eq!(at, "250,180|45,55");
}

#[test]
fn smaller_areas_interrupt_free_scrolling_within_a_covering_area() {
    let (engine, mut page) = load(r#"
        <style>
           #p { position:relative;overflow:hidden;width:500px;height:100px;scroll-snap-type:x mandatory }
           section { position:absolute;top:0;width:200px;height:80px;scroll-snap-align:start }
        </style>
        <div id=p>
          <div style="width:4000px;height:40px"></div>
          <section style="left:200px;width:3000px"></section>
          <section style="left:400px"></section>
          <section style="left:800px"></section>
          <section style="left:1400px"></section>
        </div>"#);
    let at = eval(&engine, &mut page, r#"(() => {
        const p=document.getElementById('p');
        return [450,950,1300,1650,2750].map(x => { p.scrollTo(x, 0); return p.scrollLeft }).join();
    })()"#);
    assert_eq!(at, "400,1000,1400,1650,2700");
}

const SCROLLED_RULES: &str = r#"
    <style>
      .port { container-type:scroll-state; overflow:auto; width:80px; height:100px }
      .item { width:240px; height:300px; --t:0; --r:0; --b:0; --l:0 }
      @container scroll-state(scrolled:top) { .item { --t:1 } }
      @container scroll-state(scrolled:right) { .item { --r:1 } }
      @container scroll-state(scrolled:bottom) { .item { --b:1 } }
      @container scroll-state(scrolled:left) { .item { --l:1 } }
    </style>
"#;

#[test]
fn scrolled_tracks_each_physical_axis_only_after_relative_movement() {
    for (mode, dir, x, y, expected) in [
        ("horizontal-tb", "ltr", 1, 1, "0000|0100|0110|1100|1100|1100|0110|0011|0011"),
        ("horizontal-tb", "rtl", -1, 1, "0000|0001|0011|1001|1001|1001|0011|0110|0110"),
        ("vertical-rl", "rtl", -1, -1, "0000|0001|1001|0011|0011|0011|1001|1100|1100"),
        ("sideways-lr", "ltr", 1, -1, "0000|0100|1100|0110|0110|0110|1100|1001|1001"),
    ] {
        let (engine, mut page) = load(&format!(r#"
            {SCROLLED_RULES}
            <div class=port id=p style="writing-mode:{mode};direction:{dir}"><div class=item id=a></div></div>
            <div class=port><div class=item id=other></div></div>"#));
        let got = eval(&engine, &mut page, &format!(r#"(() => {{
            const p=document.getElementById('p');
            const bits=id=>{{
                const s=getComputedStyle(document.getElementById(id));
                return ['--t','--r','--b','--l'].map(k=>s.getPropertyValue(k).trim()).join('');
            }};
            const moves=[['scrollTo',50,50],['scrollBy',25,0],['scrollBy',0,25],
                         ['scrollBy',0,-15],['scrollTo',0,0],['scrollBy',-30,-30],
                         ['scrollBy',160,200],['scrollBy',-160,0],['scrollTo',0,100]];
            return moves.map(([kind,dx,dy])=>{{
                p[kind](dx*{x},dy*{y});
                return bits('other')==='0000' ? bits('a') : 'other';
            }}).join('|');
        }})()"#));
        assert_eq!(got, expected, "{mode}/{dir}");
    }
}

#[test]
fn scrolled_ignores_resize_and_snap_corrections_after_absolute_scrolls() {
    // Keep the snap target smaller than the port so each new layout
    // has exactly one valid y position. It moves independently of the
    // most recent scrollBy, or after an absolute scroll with no history.
    for relative in [false, true] {
        let (engine, mut page) = load(&format!(r#"
            {SCROLLED_RULES}
            <div class=port id=p>
              <div id=m style="height:200px"></div>
              <div class=item id=a style="height:80px"></div>
              <div style="height:220px"></div>
            </div>"#));
        let got = eval(&engine, &mut page, &format!(r#"(() => {{
            const p=document.getElementById('p'), a=document.getElementById('a');
            const take=()=>{{
                const top=p.scrollTop;
                const s=getComputedStyle(a);
                return [top,...['--t','--r','--b','--l'].map(k=>s.getPropertyValue(k).trim())].join('');
            }};
            p.scrollTo(0,270);
            if ({relative}) p.scrollBy(0,-20);
            const first=take();
            p.style.height='330px';
            const resized=take();
            p.style.height='100px';
            a.style.scrollSnapAlign='start';
            p.style.scrollSnapType='both mandatory';
            p.scrollTo(60,125);
            const snapped=take();
            document.getElementById('m').style.height='160px';
            return [first,resized,snapped,take()].join('|');
        }})()"#));
        assert_eq!(got, if relative { "2501000|1701000|2001000|1601000" } else { "2700000|1700000|2000000|1600000" });
    }
}

#[test]
fn scrolled_does_not_assign_a_direction_to_viewport_anchoring() {
    let (engine, mut page) = load(r#"
        <style>
          html {container-type:scroll-state}
          body {height:4000px}
          div {height:100px;--direction:unknown}
          @container scroll-state(scrolled:none) { div {--direction:none} }
          @container scroll-state(scrolled:y) { div {--direction:y} }
        </style>
        <div id=a>first</div><div>second</div>"#);
    let at = eval(&engine, &mut page, r#"(() => {
        const a=document.getElementById('a');
        document.scrollingElement.scrollTop=150;
        a.style.height='200px';
        return [document.scrollingElement.scrollTop,getComputedStyle(a).getPropertyValue('--direction').trim()].join();
    })()"#);
    assert_eq!(at,"250,none");
}

#[test]
fn scrolled_tracks_relative_viewport_scrolls_from_window_and_document() {
    let (engine, mut page) = load(r#"
        <style>
          html {container-type:scroll-state}
          body {height:4000px;width:2000px}
          div {--x:none;--y:none}
          @container scroll-state(scrolled:top) { div {--y:top} }
          @container scroll-state(scrolled:bottom) { div {--y:bottom} }
          @container scroll-state(scrolled:right) { div {--x:right} }
          @container scroll-state(scrolled:left) { div {--x:left} }
        </style>
        <div id=a>marker</div>"#);
    let at = eval(&engine, &mut page, r#"(() => {
        const a=document.getElementById('a'), root=document.scrollingElement;
        function read(){
            const s=getComputedStyle(a);
            return ['--x','--y'].map(k=>s.getPropertyValue(k).trim()).join(',');
        }
        scrollTo(20,50);
        const first=read();
        scrollBy(30,0);
        const second=read();
        root.scrollBy(0,40);
        const third=read();
        root.scrollTop=0;
        scrollTo(0,0);
        scrollBy(-20,-20);
        const fourth=read();
        scrollTo(100,100);
        scrollBy(0,-20);
        return [first,second,third,fourth,read()].join('|');
    })()"#);
    assert_eq!(at,"none,none|right,none|right,bottom|right,bottom|right,top");
}

#[test]
fn a_container_left_at_a_fraction_snaps_back_to_a_whole_pixel() {
    let (engine, mut page) = load(r#"
        <div id=p style="width:200px;height:200px;overflow:auto;scroll-snap-type:y mandatory">
          <div style="height:300px"></div><div style="height:100px"></div><div id=pad style="height:200px"></div>
          <div style="height:100px;scroll-snap-align:start"></div><div style="height:900px"></div>
        </div>"#);
    engine.flush_display_list(&mut page);
    for i in 0..12 {
        // (So close to the snap position that the user's scroll ends there;
        // while it lasts, a layout change does not snap.)
        let step = 0.037 * (i + 1) as f32;
        assert!(engine.scroll_at(&mut page, 20., 20., 0., step), "{i}");
        let end = std::time::Instant::now() + std::time::Duration::from_millis(130);
        while std::time::Instant::now() < end {
            engine.tick(&mut page);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // (On a busy machine the last tick can be older than the end.)
        engine.tick(&mut page);
        let height = 201 + i;
        let at = eval(&engine, &mut page, &format!("document.getElementById('pad').style.height = '{height}px'; document.getElementById('p').scrollTop"));
        assert_eq!(at, (400 + height).to_string(), "{i}");
    }
}

/// Does the page ask to be ticked again at once after `ticks` ticks?
fn still_wants_a_tick(engine: &Engine, page: &mut Page, ticks: usize) -> bool {
    for _ in 0..ticks {
        engine.tick(page);
    }
    let now = engine.start.elapsed().as_secs_f64() * 1000.0;
    page.next_script_due().is_some_and(|due| due <= now)
}

#[test]
fn a_page_that_is_never_painted_gets_its_snap_events_and_rests() {
    let (engine, mut page) = load(SLIDES);
    eval(&engine, &mut page, "window.log = []; for (const e of ['scroll', 'scrollsnapchange', 'scrollend']) document.getElementById('port').addEventListener(e, () => log.push(e)); 0");
    still_wants_a_tick(&engine, &mut page, 3);
    eval(&engine, &mut page, "log = []; document.getElementById('port').scrollTo(280, 0); 0");
    assert!(!still_wants_a_tick(&engine, &mut page, 3));
    assert_eq!(eval(&engine, &mut page, "log.join()"), "scroll,scrollsnapchange,scrollend");
}

#[test]
fn a_page_that_is_never_painted_gets_its_visibility_events_and_rests() {
    let (engine, mut page) = load("<div style='height:9000px'></div><div id=a style='content-visibility:auto'>text</div><script>window.log = []; document.getElementById('a').addEventListener('contentvisibilityautostatechange', e => log.push(e.skipped))</script>");
    engine.flush_display_list(&mut page);
    assert!(!still_wants_a_tick(&engine, &mut page, 5));
    engine.set_page_scroll(&mut page, 0., 8600.);
    assert!(!still_wants_a_tick(&engine, &mut page, 5));
    assert!(eval(&engine, &mut page, "log.join()").ends_with("false"), "{}", eval(&engine, &mut page, "log.join()"));
}

/// Drive a hidden page as the app does for `ms`: a tick when one is due, no
/// painting. Returns how often it was ticked.
fn ticks_while_hidden(engine: &Engine, page: &mut Page, ms: u64) -> usize {
    let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    let mut ticks = 0;
    while std::time::Instant::now() < end {
        let now = engine.start.elapsed().as_secs_f64() * 1000.0;
        if page.next_script_due().is_some_and(|due| due <= now) {
            engine.tick(page);
            ticks += 1;
        } else {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    ticks
}

#[test]
fn a_hidden_page_with_pending_snap_and_visibility_events_stops_ticking() {
    let (engine, mut page) = load(&format!("{SLIDES}<div id=box style='height:200px;overflow:auto'><div style='height:9000px'></div><div id=a style='content-visibility:auto'>text</div></div>"));
    eval(&engine, &mut page, "window.log = []; document.getElementById('port').addEventListener('scrollsnapchange', () => log.push('snap')); document.getElementById('a').addEventListener('contentvisibilityautostatechange', () => log.push('visibility')); 0");
    engine.flush_display_list(&mut page);
    engine.set_page_visibility(&mut page, true);
    page.set_offscreen(true);
    ticks_while_hidden(&engine, &mut page, 100);
    eval(&engine, &mut page, "log = []; document.getElementById('port').scrollTo(280, 0); document.getElementById('box').scrollTop = 9000; 0");
    engine.flush_display_list(&mut page);
    // The events arrive in a few ticks, and then nothing is left to do.
    let ticks = ticks_while_hidden(&engine, &mut page, 300);
    assert!(ticks <= 10, "{ticks} ticks");
    assert_eq!(ticks_while_hidden(&engine, &mut page, 300), 0);
    assert!(eval(&engine, &mut page, "log.join()").contains("snap"), "{}", eval(&engine, &mut page, "log.join()"));
}

/// Tick until `scrollend` was logged and the page is quiet again.
fn finish_smooth_scroll(engine: &Engine, page: &mut Page) -> String {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::time::Instant::now() < end && !eval(engine, page, "log.join()").ends_with("scrollend") {
        ticks_while_hidden(engine, page, 20);
    }
    ticks_while_hidden(engine, page, 100);
    eval(engine, page, "log.join()")
}

const SMOOTH_LOG: &str = "window.log = []; window.seen = []; window.port = document.getElementById('port'); for (const e of ['scrollsnapchange', 'scrollend']) port.addEventListener(e, () => log.push(e)); port.addEventListener('scroll', () => seen.push(port.scrollLeft)); 0";

#[test]
fn a_smooth_scroll_glides_to_its_snap_position() {
    // (A machine that stalls for the whole scroll shows no step: once more.)
    let mut seen = String::new();
    for _ in 0..5 {
        let (engine, mut page) = load(SLIDES);
        eval(&engine, &mut page, SMOOTH_LOG);
        eval(&engine, &mut page, "port.scrollTo({ left: 200, behavior: 'smooth' }); 0");
        assert_eq!(finish_smooth_scroll(&engine, &mut page), "scrollsnapchange,scrollend");
        assert_eq!(eval(&engine, &mut page, "port.scrollLeft"), "260");
        seen = eval(&engine, &mut page, "seen.join()");
        if eval(&engine, &mut page, "String(seen.some(x => x > 0 && x < 260))") == "true" {
            return;
        }
    }
    panic!("no step between the ends: {seen}");
}

#[test]
fn a_smooth_scroll_turned_back_on_its_way_does_not_change_the_snap_target() {
    for _ in 0..5 {
        let (engine, mut page) = load(SLIDES);
        eval(&engine, &mut page, SMOOTH_LOG);
        eval(&engine, &mut page, "port.addEventListener('scroll', () => port.scrollTo({ left: 0, behavior: 'smooth' }), { once: true }); port.scrollTo({ left: 200, behavior: 'smooth' }); 0");
        let log = finish_smooth_scroll(&engine, &mut page);
        assert_eq!(eval(&engine, &mut page, "port.scrollLeft"), "0");
        // (Turned back at the end only when the machine stalled that long.)
        if eval(&engine, &mut page, "String(seen[0] < 260)") == "true" {
            assert_eq!(log, "scrollend");
            return;
        }
    }
    panic!("the scroll was never seen on its way");
}

#[test]
fn a_smooth_scroll_goes_on_when_the_snap_positions_change_on_its_way() {
    // The third slide (behind the target), then the first one (the target moves by 40).
    for (slide, width, end) in [(2, 320, "260"), (0, 340, "300")] {
        for attempt in 0.. {
            let (engine, mut page) = load(SLIDES);
            eval(&engine, &mut page, SMOOTH_LOG);
            eval(&engine, &mut page, &format!("port.addEventListener('scroll', () => {{ port.children[{slide}].style.width = '{width}px'; port.scrollLeft; }}, {{ once: true }}); port.scrollTo({{ left: 200, behavior: 'smooth' }}); 0"));
            let log = finish_smooth_scroll(&engine, &mut page);
            // (Changed at the end only when the machine stalled that long.)
            if eval(&engine, &mut page, "String(seen[0] < 260)") == "true" {
                assert_eq!(log, "scrollsnapchange,scrollend", "slide {slide}");
                assert_eq!(eval(&engine, &mut page, "port.scrollLeft"), end, "slide {slide}");
                break;
            }
            assert!(attempt < 5, "the scroll was never seen on its way");
        }
    }
}

#[test]
fn smooth_scrolls_leave_no_rounding_error_in_positions() {
    let (engine, mut page) = load("<div id=port style='width:200px;height:200px;overflow:auto'><div style='height:5000px'></div><div id=t style='height:100px'></div><div style='height:5000px'></div></div>");
    eval(&engine, &mut page, SMOOTH_LOG);
    for to in [9000, 1234, 7777] {
        eval(&engine, &mut page, &format!("log = []; port.scrollTo({{ top: {to}, behavior: 'smooth' }}); 0"));
        finish_smooth_scroll(&engine, &mut page);
    }
    assert_eq!(eval(&engine, &mut page, "document.getElementById('t').scrollIntoView(); port.scrollTop"), "5000");
}
