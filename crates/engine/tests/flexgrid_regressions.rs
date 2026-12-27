//! Regressions of flex, grid, table and sizing layout.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn load(html: &str) -> (Engine, Page) {
    let mut e = Engine::new_bundled_fonts_only();
    e.scripting = true;
    e.loader.load_scripts = true;
    let page = e.load_html(html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    (e, page)
}

fn eval(e: &Engine, page: &mut Page, js: &str) -> String {
    e.eval_in_page(page, js).trim_matches(|c| c == '\'' || c == '"').to_string()
}

/// The `offsetTop` (`offsetLeft`) of the elements matching `selector`.
fn offsets(html: &str, selector: &str, side: &str) -> String {
    let (e, mut page) = load(html);
    eval(&e, &mut page, &format!("Array.from(document.querySelectorAll('{selector}'), x => x.offset{side}).join(' ')"))
}

/// A row of baseline-aligned flex items: a 20px box and `other`.
fn baseline_row(align: &str, other: &str) -> String {
    format!(
        "<!doctype html><style>body {{ margin: 0 }} .row {{ display: flex; position: relative; line-height: 0; align-items: {align}; }} \
         s {{ display: inline-block; width: 20px; height: 20px; }} td {{ padding: 5px; }} table {{ border-spacing: 0 }} \
         caption {{ height: 20px; margin: 10px }} fieldset {{ padding: 10px; border: solid 10px; margin: 0 }}</style>\
         <div class=row><div class=probe><s></s></div>{other}</div>"
    )
}

#[test]
fn a_scroll_container_item_keeps_its_baseline_inside_its_border_box() {
    let item = "<div style='overflow: hidden; height: 80px; border: solid 5px'><div style='margin-top: -200px'><s></s></div></div>";
    // The content's baseline is above the box: its top edge stands for it.
    assert_eq!(offsets(&baseline_row("first baseline", item), ".probe", "Top"), "0");
    assert_eq!(offsets(&baseline_row("first baseline", item), ".row > div:last-child", "Top"), "20");
}

#[test]
fn a_table_item_has_the_baselines_of_its_rows_not_of_its_captions() {
    let table = "<table><caption>top</caption><tr><td><s></s></td></tr><tr><td><s></s></td></tr><caption style='caption-side: bottom'>bottom</caption></table>";
    // Caption 40px, then rows of 30px with their baselines 25px down.
    assert_eq!(offsets(&baseline_row("first baseline", table), ".probe", "Top"), "45");
    assert_eq!(offsets(&baseline_row("last baseline", table), ".probe", "Top"), "75");
    // A row without a baseline has the lowest content edge of its cells.
    let empty = "<table><tr><td style='border: solid 10px'></td><td style='border: solid 5px'></td><td style='border: solid 20px'></td></tr></table>";
    assert_eq!(offsets(&baseline_row("first baseline", empty), ".probe", "Top"), "20");
}

#[test]
fn a_fieldset_item_takes_no_baseline_from_its_legend() {
    let fieldset = "<fieldset><legend><s></s></legend><s></s></fieldset>";
    let plain = offsets(&baseline_row("first baseline", "<fieldset><s></s></fieldset>"), ".probe", "Top");
    let top: f32 = plain.parse().unwrap();
    assert_eq!(offsets(&baseline_row("first baseline", fieldset), ".probe", "Top"), format!("{}", top + 20.0));
    // A legend alone gives the item no baseline: one is synthesized.
    let alone = "<fieldset><legend><s></s></legend></fieldset>";
    assert_eq!(
        offsets(&baseline_row("first baseline", alone), ".probe", "Top"),
        offsets(&baseline_row("first baseline", &alone.replace("<fieldset>", "<fieldset style='contain: layout'>")), ".probe", "Top"),
    );
}

#[test]
fn a_multicol_item_takes_its_highest_first_and_lowest_last_baseline() {
    let columns = "<div style='columns: 3; width: 90px; column-gap: 0; column-fill: auto'>\
        <div style='break-after: column; padding-top: 30px'><s></s></div><div style='break-after: column'><s></s></div>\
        <div style='padding-top: 50px'><s></s></div></div>";
    assert_eq!(offsets(&baseline_row("first baseline", columns), ".probe", "Top"), "0");
    assert_eq!(offsets(&baseline_row("first baseline", columns), ".row > div:last-child", "Top"), "0");
    assert_eq!(offsets(&baseline_row("last baseline", columns), ".probe", "Top"), "50");
}

#[test]
fn a_grid_takes_its_first_baseline_from_a_group_of_the_other_preference() {
    let grid = "<div style='display: grid; grid-template-columns: 30px 30px; align-items: last baseline'>\
        <div style='align-self: start'><s></s></div><div style='padding-top: 15px'><s></s></div></div>";
    assert_eq!(offsets(&baseline_row("first baseline", grid), ".probe", "Top"), "15");
}

#[test]
fn orthogonal_items_share_baselines_across_a_column() {
    let html = "<!doctype html><style>body { margin: 0 } #c { display: flex; flex-direction: column; align-items: first baseline; width: 200px; position: relative; line-height: 20px; } \
        #c > div { writing-mode: vertical-lr; } s { display: inline-block; width: 20px; height: 20px; vertical-align: top }</style>\
        <div id=c><div style='padding-left: 30px'><s></s></div><div><s></s></div></div>";
    assert_eq!(offsets(html, "#c > div", "Left"), "0 30");
}

/// The border-box sizes (`offsetWidth`) of the elements with class `t`.
fn sizes(body: &str, side: &str) -> String {
    let (e, mut page) = load(&format!(
        "<!doctype html><style>body {{ margin: 0 }} .c {{ width: 50px; height: 40px; }} .t {{ margin: 0 3px 0 2px; width: stretch; height: 10px; }}</style>{body}"
    ));
    eval(&e, &mut page, &format!("Array.from(document.querySelectorAll('.t'), x => x.offset{side}).join(' ')"))
}

#[test]
fn a_stretch_width_leaves_room_for_the_margins_of_flex_and_grid_items() {
    let column = "<div class=c style='display: flex; flex-direction: column; align-items: center'><div class=t></div></div>";
    assert_eq!(sizes(column, "Width"), "45");
    let wrapped = "<div class=c style='display: flex; flex-flow: column wrap'><div class=t></div><div style='width: 60px'></div></div>";
    assert_eq!(sizes(wrapped, "Width"), "55");
    let grid = "<div class=c style='display: grid; justify-items: center; grid-template-columns: 35px'><div class=t></div></div>";
    assert_eq!(sizes(grid, "Width"), "30");
}

#[test]
fn a_stretch_height_fills_a_flex_line() {
    let row = "<div style='display: flex; align-items: center'><div class=t style='height: stretch; width: 10px'></div><div style='height: 50px'></div></div>";
    assert_eq!(sizes(row, "Height"), "50");
}

#[test]
fn table_properties_reject_other_values() {
    let (e, mut page) = load("<!doctype html><div id=d></div>");
    let js = "const s = document.getElementById('d').style; [['table-layout', 'none'], ['border-collapse', 'none'], ['border-spacing', '10%'], ['caption-side', 'auto'], ['empty-cells', 'auto']].map(([p, v]) => { s.setProperty(p, v); return s.getPropertyValue(p); }).join('')";
    assert_eq!(eval(&e, &mut page, js), "");
}

#[test]
fn keyword_height_limits_bound_a_definite_height_of_flex_and_grid_containers() {
    let html = "<!doctype html><style>body { margin: 0 } .t > div { height: 25px }</style>\
        <div class=t style='display: flex; height: 0; min-height: max-content'><div></div></div>\
        <div class=t style='display: flex; height: 200px; max-height: max-content'><div></div></div>\
        <div class=t style='display: grid; height: 200px; max-height: min-content'><div></div></div>\
        <div class=t style='display: flex; height: 200px; min-height: max-content'><div></div></div>";
    assert_eq!(offsets(html, ".t", "Height"), "25 25 25 200");
}

#[test]
fn a_control_with_a_percentage_size_is_compressible_as_a_flex_item() {
    let html = "<!doctype html><style>body { margin: 0 } .f { display: flex; width: 300px } .s { flex: 0 0 200px } \
        input { min-inline-size: auto; appearance: none; border: 0; padding: 0; margin: 0 }</style>\
        <div class=f><div class=s></div><input class=t style='width: 100%'></div>\
        <div class=f><div class=s></div><input class=t type=number style='width: calc(140px + 100%)'></div>";
    assert_eq!(offsets(html, ".t", "Width"), "100 140");
}

#[test]
fn an_inline_svg_has_the_natural_size_of_its_attributes_not_of_its_raster() {
    let html = "<!doctype html><style>body { margin: 0 } div { width: max-content } svg { display: block; height: auto }</style>\
        <div><svg width=40 viewBox='0 0 4 1'></svg></div><div><svg height=100 viewBox='0 0 100 100'></svg></div>\
        <div><svg viewBox='0 0 4 1'></svg></div>";
    assert_eq!(offsets(html, "div", "Width"), "40 100 0");
    assert_eq!(offsets(html, "div", "Height"), "10 100 0");
}

#[test]
fn a_zero_width_or_height_is_a_natural_dimension_of_an_svg_image() {
    let svg = |attrs: &str| format!("data:image/svg+xml,<svg xmlns=%22http://www.w3.org/2000/svg%22 {attrs}></svg>");
    let html = format!(
        "<!doctype html><style>body {{ margin: 0 }} img {{ display: block }}</style><img src='{}'><img src='{}'><img src='{}'>",
        svg("width=%22100%22 height=%220%22"), svg("width=%22100%22 height=%220%22 viewBox=%220 0 1 1%22"), svg("width=%220%22 height=%22100%22"),
    );
    assert_eq!(offsets(&html, "img", "Width"), "100 100 0");
    assert_eq!(offsets(&html, "img", "Height"), "0 100 100");
}

#[test]
fn an_svg_image_with_a_zero_size_takes_its_ratio_from_the_viewbox() {
    let img = |style: &str, attrs: &str| format!("<img style='{style}' src='data:image/svg+xml,<svg xmlns=%22http://www.w3.org/2000/svg%22 {attrs}></svg>'>");
    let (zero, both) = ("width=%220%22 height=%2250%22 viewBox=%220 0 2 1%22", "width=%220%22 height=%220%22 viewBox=%220 0 2 1%22");
    let images = [
        img("width: 100px", zero),
        img("height: 100px", zero),
        img("", zero),
        img("min-width: 20px", zero),
        img("width: 100px", both),
        img("", both),
        // Without a `viewBox` there is no ratio.
        img("width: 100px", "width=%220%22 height=%2250%22"),
    ]
    .concat();
    let css = "<!doctype html><style>body { margin: 0 } img { display: block; flex: none; justify-self: start }</style>";
    // (The used main size of a flex item is definite, zero included, and gives
    // the cross size through the ratio.)
    for (parent, natural) in [("display: block", 50), ("display: flex; align-items: start; width: 900px", 0), ("display: grid; width: 900px; align-items: start", 50)] {
        let html = format!("{css}<div style='{parent}'>{images}</div>");
        assert_eq!(offsets(&html, "img", "Width"), "100 200 0 20 100 0 100", "{parent}");
        assert_eq!(offsets(&html, "img", "Height"), format!("50 100 {natural} 10 50 0 50"), "{parent}");
    }
}

#[test]
fn grid_rows_align_inside_a_maximum_height() {
    let html = "<!doctype html><style>body { margin: 0 }</style>\
        <div style='position: relative; display: grid; grid-template-rows: 150px; max-height: 100px; align-content: unsafe end'><div id=a></div></div>";
    assert_eq!(offsets(html, "#a", "Top"), "-50");
}

#[test]
fn a_grid_lanes_item_has_the_lowest_last_baseline_of_its_lanes() {
    let lanes = "<div style='display: grid-lanes; grid-template-columns: 20px 20px'>\
        <div style='padding-top: 30px'><s></s></div><div><s></s></div><div><s></s></div></div>";
    assert_eq!(offsets(&baseline_row("last baseline", lanes), ".probe", "Top"), "30");
}

#[test]
fn reversed_column_lanes_fall_back_to_the_items_own_start_for_baselines() {
    let html = "<!doctype html><style>body { margin: 0 }</style>\
        <div style='position: relative; display: grid-lanes; grid-lanes-direction: column fill-reverse; grid-template-columns: 80px; justify-items: baseline; line-height: 20px'>\
        <div id=a style='writing-mode: vertical-rl; width: 20px; height: 20px'>x</div></div>";
    assert_eq!(offsets(html, "#a", "Left"), "60");
}

#[test]
fn table_cells_inherit_the_vertical_alignment_of_their_row() {
    let html = "<!doctype html><style>body { margin: 0 } table { border-spacing: 0 } td { padding: 0 } \
        span { display: block; height: 10px }</style>\
        <table><tr style='vertical-align: bottom'><td style='height: 50px'><span id=a></span></td></tr></table>\
        <table><tr><td style='height: 50px'><span id=b></span></td></tr></table>";
    assert_eq!(offsets(html, "#a, #b", "Top"), "40 20");
}

#[test]
fn an_orthogonal_control_with_a_percentage_height_is_compressible() {
    let html = "<!doctype html><div style='display: flex; flex-direction: column; height: 300px; width: 40px'>\
        <div style='flex: 0 0 200px'></div>\
        <input id=a style='writing-mode: vertical-lr; height: 100%; appearance: none; border: 0; padding: 0; margin: 0'></div>";
    assert_eq!(offsets(html, "#a", "Height"), "100");
}

#[test]
fn a_scroll_container_keeps_its_central_baseline_inside_its_border_box() {
    let html = "<!doctype html><style>body { margin: 0 } .t { display: flex; position: relative; writing-mode: vertical-rl; \
        line-height: 0; font-size: 20px; inline-size: 100px; align-items: last baseline } span { display: inline-block; width: 1em; height: 1em }</style>\
        <div class=t><div id=a><span></span></div><div style='overflow: hidden; block-size: 40px'><div style='margin-block-start: -200px'><span></span></div></div></div>";
    let x: f32 = offsets(html, "#a", "Left").parse().unwrap();
    assert!((0.0..=60.0).contains(&x), "{x}");
}

#[test]
fn a_column_has_the_baseline_of_its_first_box_not_of_a_box_pulled_above_it() {
    let multicol = "<div style='columns: 1; width: 40px'><div style='padding-top: 30px'><s></s></div><div style='margin-top: -50px'><s></s></div></div>";
    assert_eq!(offsets(&baseline_row("first baseline", multicol), ".probe", "Top"), "30");
}

#[test]
fn table_cells_ignore_min_and_max_height() {
    let html = "<!doctype html><style>body { margin: 0 } table { border-spacing: 0 } td { padding: 0; line-height: 20px }</style>\
        <table><tr><td class=c style='min-height: 80px'>x</td></tr></table>\
        <table><tr><td class=c style='max-height: 5px'>x</td></tr></table>";
    assert_eq!(offsets(html, ".c", "Height"), "20 20");
}

#[test]
fn an_empty_cell_does_not_move_the_baseline_of_its_row() {
    let html = "<!doctype html><style>body { margin: 0 } table { border-spacing: 0 } td { padding: 0; height: 40px; vertical-align: baseline; line-height: 0 } \
        s { display: inline-block; width: 20px; height: 20px }</style><table><tr><td class=c><s></s></td><td></td></tr></table>";
    assert_eq!(offsets(html, "s", "Top"), "0");
    assert_eq!(offsets(html, ".c", "Height"), "40");
}

#[test]
fn an_inline_block_takes_no_baseline_from_the_cell_edges_of_a_table_inside_it() {
    let html = "<!doctype html><style>body { margin: 0 } span { display: inline-block; width: 20px; height: 100px; vertical-align: baseline } \
        table { border-spacing: 0 } td { padding: 0 } td div { height: 40px }</style>\
        <span id=a></span><span id=b><table><tr><td><div></div></td></tr></table></span>";
    assert_eq!(offsets(html, "#a, #b", "Top"), "0 0");
}

#[test]
fn a_picture_with_a_width_and_a_percentage_maximum_is_compressible() {
    // The logo gives way to the icons beside it, as in many shop headers.
    let head = |logo: &str| format!(
        "<!doctype html><style>* {{ box-sizing: border-box }} body {{ margin: 0 }} .head {{ display: grid; width: 330px; grid-template-areas: 'logo icons' 'search search' }} \
         .logo {{ grid-area: logo; display: flex }} .icons {{ grid-area: icons; justify-self: end; width: 210px; height: 40px }} .search {{ grid-area: search; height: 40px }} \
         h1 {{ display: flex; flex: 1 1 auto; margin: 0 }} canvas {{ width: 250px; max-width: 100%; height: auto; vertical-align: middle }}</style>\
         <div class=head>{logo}<div class=icons></div><div class=search></div></div>"
    );
    let logo = "<canvas width=500 height=50></canvas>";
    for nested in [format!("<div class=logo><h1><a href=x>{logo}</a></h1></div>"), format!("<div class=logo style='display: block'>{logo}</div>")] {
        assert_eq!(offsets(&head(&nested), ".search, canvas", "Width"), "120 330", "{nested}");
    }
    // The contribution of the picture itself, in a line and as an item.
    let small = |display: &str, style: &str| {
        let html = format!("<!doctype html><style>* {{ box-sizing: border-box }}</style><div id=w style='width: min-content; display: {display}'><canvas width=300 height=30 style='{style}'></canvas></div>");
        offsets(&html, "#w", "Width")
    };
    for display in ["block", "flex", "grid"] {
        assert_eq!(small(display, "width: 250px; max-width: 100%"), "0", "{display}");
        assert_eq!(small(display, "width: 250px; max-width: 100%; min-width: 40px"), "40", "{display}");
        assert_eq!(small(display, "width: 250px; max-width: 100%; padding: 0 5px"), "10", "{display}");
        assert_eq!(small(display, "width: 250px; max-width: 300px"), "250", "{display}");
        assert_eq!(small(display, "width: 250px"), "250", "{display}");
    }
}

#[test]
fn a_text_field_is_not_as_wide_as_its_placeholder() {
    let ph = "placeholder='Enter here the address of the delivery (for example Long Street 1, 12345 City)'";
    let size = |style: &str, holder: &str| {
        let html = format!("<!doctype html><style>* {{ box-sizing: border-box }} input {{ margin: 0; padding: 0; border: 0; font: 16px sans-serif }}</style>\
            <div style='width: 0'><div id=w style='width: min-content'>{}</div></div>", holder.replace("INPUT", &format!("<input {ph} style='{style}'>")));
        offsets(&html, "#w", "Width")
    };
    let default = size("", "INPUT");
    assert_ne!(default, "0");
    // A percentage gives way; the keywords are the default width.
    assert_eq!(size("width: 98%", "INPUT"), "0");
    assert_eq!(size("width: 98%", "<label style='display: block; width: 100%'>INPUT</label>"), "0");
    assert_eq!(size("width: 98%", "<div style='display: flex'><label style='width: 100%'>INPUT</label></div>"), "0");
    assert_eq!(size("width: 98%", "<div style='display: flex'>INPUT</div>"), "0");
    assert_eq!(size("width: min-content", "INPUT"), default);
    assert_eq!(size("width: max-content", "INPUT"), default);
    assert_eq!(size("width: 98%", "<select style='width: 100%; border: 0; padding: 0'><option>abcdef</select>"), "0");
}

#[test]
fn a_table_as_wide_as_its_contents_is_placed_by_its_margins() {
    let left = |outer: &str, table: &str| {
        let html = format!("<!doctype html><style>body {{ margin: 0 }} .o {{ width: 300px }} .c {{ width: 100px; height: 10px }}</style><div class=o {outer}><div id=t style='display: table; {table}'><div class=c></div></div></div>");
        offsets(&html, "#t", "Left")
    };
    assert_eq!(left("", ""), "0");
    assert_eq!(left("", "margin: 0 auto"), "100");
    assert_eq!(left("", "margin: 0 20px 0 auto"), "180");
    assert_eq!(left("", "margin: 0 auto 0 20px"), "20");
    assert_eq!(left("", "margin: 0 auto; min-width: 200px"), "50");
    assert_eq!(left("", "margin: 0 auto; float: left"), "0");
    assert_eq!(left("style='width: 60px'", "margin: 0 auto"), "0");
    assert_eq!(left("align=center", ""), "100");
    assert_eq!(left("dir=rtl", ""), "200");
    assert_eq!(left("dir=rtl", "margin: 0 auto"), "100");
}

#[test]
fn a_percentage_width_leaves_the_ratio_to_the_height_when_measured() {
    let size = |style: &str| {
        let html = format!("<!doctype html><div style='display: flex; width: 60px; font: 10px sans-serif'><div id=w style='flex: 1 1 0%'><div style='height: 120px; aspect-ratio: 3 / 4; {style}'>x</div></div><div>y</div></div>");
        offsets(&html, "#w", "Width")
    };
    for style in ["", "width: 100%", "width: calc(100% - 0px)", "width: 100%; display: flex", "width: 50%", "width: 100%; max-height: 120px; height: 500px"] {
        assert_eq!(size(style), "90", "{style}");
    }
    assert_eq!(size("width: 100%; padding: 0 5px"), "100");
}
