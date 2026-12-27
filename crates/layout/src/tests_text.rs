//! CSS Text tests: justification, text-align-last, tab stops.

use crate::tree::{BoxKind, FragmentKind, LayoutBox, LayoutTree};
use crate::{layout, LayoutContext};
use rabbithole_css::{parse_stylesheet, MediaEnv};
use rabbithole_dom::Document;
use rabbithole_gfx::{FontContext, Rect};
use rabbithole_style::{style_tree, StyledTree};
use std::collections::HashMap;

struct Fx {
    doc: Document,
    styles: StyledTree,
    fonts: FontContext,
}

impl Fx {
    fn new(html: &str) -> Fx {
        let doc = rabbithole_html::parse(html);
        let env = MediaEnv { width: 800.0, height: 600.0, screen: true, scripting: true };
        let css = "html, body { margin: 0; padding: 0; } div { font: 20px/20px monospace; }";
        let styles = style_tree(&doc, &[parse_stylesheet(css)], &env);
        Fx { doc, styles, fonts: FontContext::new() }
    }

    fn layout(&self) -> LayoutTree {
        let images = HashMap::new();
        let bgs = HashMap::new();
        let scrolls = HashMap::new();
        let ctx = LayoutContext {
            doc: &self.doc,
            styles: &self.styles,
            fonts: &self.fonts,
            images: &images,
            background_images: &bgs,
            viewport_width: 800.0,
            viewport_height: 600.0,
            scroll_offsets: &scrolls,
            page_scroll: (0.0, 0.0),
        };
        layout(&ctx)
    }

    fn block<'t>(&self, tree: &'t LayoutTree, id: &str) -> &'t LayoutBox {
        let node = self.doc.element_by_id(id).unwrap_or_else(|| panic!("no #{id}"));
        fn find(b: &LayoutBox, n: usize) -> Option<&LayoutBox> {
            if b.node == Some(n) && b.kind != BoxKind::Text && b.pseudo.is_none() {
                return Some(b);
            }
            b.children.iter().find_map(|c| find(c, n))
        }
        find(&tree.root, node).unwrap_or_else(|| panic!("no box for #{id}"))
    }
}

/// (text, rect) of the text fragments of each line.
fn lines(b: &LayoutBox) -> Vec<Vec<(String, Rect)>> {
    b.lines
        .iter()
        .map(|l| {
            l.fragments
                .iter()
                .filter_map(|f| match &f.kind {
                    FragmentKind::Text { text, .. } => Some((text.to_string(), f.rect)),
                    _ => None,
                })
                .collect()
        })
        .collect()
}

#[test]
fn only_decorated_fragments_carry_line_metrics() {
    let fx = Fx::new("<div id=t>plain<span style='text-decoration:underline'>under<span style='text-decoration:overline'>both</span></span>end</div>");
    let tree = fx.layout();
    let mut found = Vec::new();
    for fragment in fx.block(&tree, "t").lines.iter().flat_map(|l| &l.fragments) {
        if let FragmentKind::Text { text, decoration_info, .. } = &fragment.kind {
            let count = decoration_info.as_ref().map(|info| {
                assert!(info.list.iter().all(|d| d.metrics.1 > 0.0));
                info.list.len()
            });
            found.push((text.as_ref(), count));
        }
    }
    assert_eq!(found, [("plain", None), ("under", Some(1)), ("both", Some(2)), ("end", None)]);
}

#[test]
fn justify_expands_spaces_but_not_the_last_line() {
    let fx = Fx::new("<div id=d style='width:200px;text-align:justify'>aa bb cc dd ee ff gg</div>");
    let t = fx.layout();
    let ls = lines(fx.block(&t, "d"));
    assert!(ls.len() >= 2);
    // The first line reaches the right edge.
    let last = ls[0].last().unwrap().1;
    assert!((last.right() - 200.0).abs() < 0.5, "{:?}", ls[0]);
    // The last line is start-aligned (not stretched).
    let end = ls.last().unwrap().last().unwrap().1.right();
    assert!(end < 150.0, "{:?}", ls.last());
}

#[test]
fn text_align_last_applies_to_the_last_line() {
    let fx = Fx::new("<div id=d style='width:200px;text-align-last:right'>ab</div>");
    let t = fx.layout();
    let ls = lines(fx.block(&t, "d"));
    assert!((ls[0].last().unwrap().1.right() - 200.0).abs() < 0.5, "{:?}", ls);
}

#[test]
fn justify_all_stretches_the_last_line() {
    let fx = Fx::new("<div id=d style='width:200px;text-align:justify-all'>ab cd</div>");
    let t = fx.layout();
    let ls = lines(fx.block(&t, "d"));
    assert!((ls[0].last().unwrap().1.right() - 200.0).abs() < 0.5, "{:?}", ls);
    assert!(ls[0][0].1.x.abs() < 0.5);
}

#[test]
fn text_justify_none_disables_justification() {
    let fx = Fx::new("<div id=d style='width:200px;text-align:justify-all;text-justify:none'>ab cd</div>");
    let t = fx.layout();
    let ls = lines(fx.block(&t, "d"));
    assert!(ls[0].last().unwrap().1.right() < 150.0, "{:?}", ls);
}

#[test]
fn tabs_advance_to_tab_stops() {
    // Monospace 20px: a space is 12px wide (0.6em), tab-size 4 = 48px.
    let fx = Fx::new("<div id=d style='white-space:pre;tab-size:4'>a\tb\n\tc</div>");
    let t = fx.layout();
    let b = fx.block(&t, "d");
    let ls = lines(b);
    let x_of = |l: &Vec<(String, Rect)>, s: &str| l.iter().find(|f| f.0 == s).map(|f| f.1.x).unwrap();
    let stop = x_of(&ls[0], "b");
    assert!((stop - x_of(&ls[1], "c")).abs() < 0.5, "{:?}", ls);
    assert!(stop > 30.0 && stop < 60.0, "{:?}", ls);
}

#[test]
fn tab_size_length_and_half_ch_threshold() {
    // Stops every 10px; a stop closer than 0.5ch (6px) is skipped.
    let fx = Fx::new("<div id=d style='white-space:pre;tab-size:10px'>\tb</div>");
    let t = fx.layout();
    let ls = lines(fx.block(&t, "d"));
    let b = ls[0].iter().find(|f| f.0 == "b").unwrap().1.x;
    assert!((b - 10.0).abs() < 0.5, "{:?}", ls);
    let fx = Fx::new("<div id=d style='white-space:pre;tab-size:4px'>\tb</div>");
    let t = fx.layout();
    let ls = lines(fx.block(&t, "d"));
    let b = ls[0].iter().find(|f| f.0 == "b").unwrap().1.x;
    assert!((b - 8.0).abs() < 0.5, "{:?}", ls);
}

#[test]
fn soft_hyphen_shows_a_hyphen_at_the_break() {
    // 20px monospace: 12px per character; 6 characters fit.
    let fx = Fx::new("<div id=d style='width:72px'>abc\u{ad}defgh</div>");
    let t = fx.layout();
    let ls = lines(fx.block(&t, "d"));
    assert_eq!(ls.len(), 2, "{ls:?}");
    let first: String = ls[0].iter().map(|f| f.0.as_str()).collect();
    assert!(first == "abc\u{2010}" || first == "abc-", "{ls:?}");
    let fx = Fx::new("<div id=d style='width:72px;hyphens:none'>abc\u{ad}defgh</div>");
    let t = fx.layout();
    assert_eq!(lines(fx.block(&t, "d")).len(), 1);
}

#[test]
fn no_break_before_closing_punctuation_after_a_space() {
    // "aaaa !" does not fit in 5 characters but may not break before "!".
    let fx = Fx::new("<div id=d style='width:60px'>aaaa !</div>");
    let t = fx.layout();
    assert_eq!(lines(fx.block(&t, "d")).len(), 1);
    let fx = Fx::new("<div id=d style='width:60px'>aaaa bb</div>");
    let t = fx.layout();
    assert_eq!(lines(fx.block(&t, "d")).len(), 2);
}

#[test]
fn balanced_groups_between_forced_breaks() {
    let fx = Fx::new("<div id=d style='width:300px;text-wrap:balance'>aa bb cc dd ee ff gg hh ii jj kk ll mm<br>x</div>");
    let t = fx.layout();
    let ls = lines(fx.block(&t, "d"));
    // The first group is balanced (both lines about as wide), the second
    // keeps its single line.
    let w = |l: &Vec<(String, Rect)>| l.last().unwrap().1.right() - l[0].1.x;
    assert_eq!(ls.len(), 3, "{ls:?}");
    assert!((w(&ls[0]) - w(&ls[1])).abs() <= 40.0, "{ls:?}");
}

fn line_texts(b: &LayoutBox) -> Vec<String> {
    lines(b).iter().map(|l| l.iter().map(|f| f.0.as_str()).collect::<String>().trim().to_owned()).collect()
}

#[test]
fn balancing_does_not_cut_words_to_narrow_the_lines() {
    let fx = Fx::new("<div id=d style='width:15ch;overflow-wrap:break-word;text-wrap:balance'>CONTROLLING YOUR BU</div>");
    let t = fx.layout();
    assert_eq!(line_texts(fx.block(&t, "d")), ["CONTROLLING", "YOUR BU"]);
}

#[test]
fn text_beside_a_float_is_balanced() {
    let fx = Fx::new("<div id=d style='width:23.5ch;text-wrap:balance'><div style='float:left;width:8ch;height:40px'></div>abc de fg hij klm nop qrst uvw xyz!</div>");
    let t = fx.layout();
    assert_eq!(line_texts(fx.block(&t, "d")), ["abc de fg", "hij klm", "nop qrst uvw xyz!"]);
}

#[test]
fn text_box_trim_reaches_the_first_line_past_the_start_of_a_split_inline() {
    let fx = Fx::new("<div id=d style='font:20px/40px monospace;text-box-trim:trim-both;text-box-edge:text'><span><div>A</div></span></div><div id=c style='font:20px/40px monospace'>A</div>");
    let t = fx.layout();
    let (d, plain) = (fx.block(&t, "d").rect.h, fx.block(&t, "c").rect.h);
    assert!(d < plain - 10.0, "{d} {plain}");
}

#[test]
fn hyphenation_honours_the_character_limits() {
    let fx = Fx::new("<div id=a lang=en style='width:1ch;hyphens:auto;hyphenate-character:\"-\";hyphenate-limit-chars:auto 2 4'>example</div><div id=b lang=en style='width:1ch;hyphens:auto;hyphenate-limit-chars:8'>example</div>");
    let t = fx.layout();
    assert_eq!(line_texts(fx.block(&t, "a")), ["ex-", "ample"]);
    assert_eq!(line_texts(fx.block(&t, "b")), ["example"]);
}

#[test]
fn a_hyphenation_point_whose_hyphen_does_not_fit_is_not_used() {
    let fx = Fx::new("<div id=d style='width:5.5ch'>im&shy;ple&shy;men</div>");
    let t = fx.layout();
    assert_eq!(line_texts(fx.block(&t, "d")), ["im\u{2010}", "ple\u{2010}", "men"]);
}

#[test]
fn word_spacing_widens_no_break_spaces_when_painted() {
    let fx = Fx::new("<div id=d style='word-spacing:10px'>a&nbsp;b</div>");
    let t = fx.layout();
    let spacing: Vec<f32> = fx.block(&t, "d").lines[0].fragments.iter().filter_map(|f| match &f.kind {
        FragmentKind::Text { word_spacing, .. } => Some(*word_spacing),
        _ => None,
    }).collect();
    assert_eq!(spacing, [10.0]);
}

#[test]
fn the_common_ancestor_decides_a_break_between_two_elements() {
    let fx = Fx::new("<div id=d style='width:1em'>\u{53e3}<span style='white-space:pre'>\u{53e3}</span></div><div id=b style='width:40px;word-break:break-all'>abc<span style='white-space:nowrap'>xyz</span></div>");
    let t = fx.layout();
    assert_eq!(line_texts(fx.block(&t, "d")), ["\u{53e3}", "\u{53e3}"]);
    assert_eq!(line_texts(fx.block(&t, "b")), ["abc", "xyz"]);
}

#[test]
fn a_right_to_left_plaintext_line_aligns_by_its_own_direction() {
    let fx = Fx::new("<div id=d style='width:200px;unicode-bidi:plaintext;text-align:end'>ab<br>\u{5d0}\u{5d1}</div>");
    let t = fx.layout();
    let ls = lines(fx.block(&t, "d"));
    assert!((ls[0].last().unwrap().1.right() - 200.0).abs() < 0.5, "{ls:?}");
    assert!(ls[1].iter().map(|f| f.1.x).fold(f32::MAX, f32::min).abs() < 0.5, "{ls:?}");
}

#[test]
fn a_mixed_run_of_preserved_and_ideographic_spaces_hangs() {
    let fx = Fx::new("<div id=d style='width:2.5em;white-space:pre-wrap'>\u{3042}\u{3042}<span>\u{3000}\u{3000} \u{3000} \u{3000}</span>\u{3042}\u{3042}</div>");
    let t = fx.layout();
    assert_eq!(fx.block(&t, "d").lines.len(), 2);
}

#[test]
fn a_forced_break_ends_the_bidi_paragraph() {
    let fx = Fx::new("<div id=d style='direction:rtl;width:300px'>abc.<br>x</div>");
    let t = fx.layout();
    let mut first = lines(fx.block(&t, "d")).remove(0);
    first.sort_by(|a, b| a.1.x.total_cmp(&b.1.x));
    // (A mark tells the shaper that the full stop runs right to left.)
    assert_eq!(first.iter().map(|f| f.0.trim_start_matches('\u{202e}')).collect::<String>(), ".abc");
}

#[test]
fn a_text_area_keeps_the_spaces_of_its_value() {
    let fx = Fx::new("<textarea id=d style='white-space:normal;width:300px'>a\nb</textarea>");
    let t = fx.layout();
    assert_eq!(fx.block(&t, "d").children.first().map_or(0, |c| c.lines.len()).max(fx.block(&t, "d").lines.len()), 2);
}

#[test]
fn preserved_spaces_hang_at_the_end_of_right_to_left_lines() {
    let fx = Fx::new("<div id=d style='direction:rtl;width:3ch;white-space:pre-wrap'>XXX   X</div>");
    let t = fx.layout();
    let ls = lines(fx.block(&t, "d"));
    let right = |l: &[(String, Rect)]| l.iter().map(|f| f.1.right()).fold(0.0, f32::max);
    assert!((right(&ls[0]) - right(&ls[1])).abs() < 0.5, "{ls:?}");
    assert_eq!(ls[0].iter().map(|f| f.0.as_str()).collect::<String>(), "XXX");
}

#[test]
fn letter_spacing_is_not_applied_at_the_line_end() {
    let fx = Fx::new("<div id=d style='letter-spacing:10px;width:300px;text-align:right'>ab</div>");
    let t = fx.layout();
    let ls = lines(fx.block(&t, "d"));
    assert!((ls[0].last().unwrap().1.right() - 300.0).abs() < 0.5, "{ls:?}");
}

#[test]
fn justified_lines_keep_whole_fragments_with_word_spacing() {
    let fx = Fx::new("<div id=d style='width:200px;text-align:justify'>aa bb cc dd ee ff gg</div>");
    let t = fx.layout();
    let b = fx.block(&t, "d");
    let first = &b.lines[0];
    let texts: Vec<_> = first.fragments.iter().filter_map(|f| match &f.kind {
        FragmentKind::Text { word_spacing, .. } => Some((*word_spacing, f.rect)),
        _ => None,
    }).collect();
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].0 > 0.0);
    assert!((texts[0].1.right() - 200.0).abs() < 0.5, "{texts:?}");
}

#[test]
fn break_all_cuts_words_where_lines_end() {
    // 20px monospace: about 12px per character; 5 fit on a line.
    let fx = Fx::new("<div id=d style='width:61px;word-break:break-all'>abcdefgh ijklm</div>");
    let t = fx.layout();
    let ls = lines(fx.block(&t, "d"));
    let texts: Vec<String> = ls.iter().map(|l| l.iter().map(|f| f.0.as_str()).collect::<String>()).collect();
    assert_eq!(texts.len(), 3, "{texts:?}");
    assert!(texts[0].starts_with("abcde"), "{texts:?}");
    // No break before a comma (it overflows with its letter).
    let fx = Fx::new("<div id=d style='width:12px;word-break:break-all'>a,</div>");
    let t = fx.layout();
    assert_eq!(lines(fx.block(&t, "d")).len(), 1);
}

#[test]
fn text_indent_skips_anonymous_blocks_after_a_block() {
    // Only the first formatted line is indented: the text after the block
    // child is in an anonymous block that is not the first.
    let fx = Fx::new("<div id=d style='width:300px;text-indent:40px'>aa<div style='text-indent:0'>bb</div>cc</div>");
    let t = fx.layout();
    let d = fx.block(&t, "d");
    let xs: Vec<f32> = d.children.iter().filter_map(|c| lines(c).first().and_then(|l| l.first()).map(|f| f.1.x)).collect();
    assert_eq!(xs.len(), 3, "{xs:?}");
    assert!((xs[0] - 40.0).abs() < 0.5, "{xs:?}");
    assert!(xs[2].abs() < 0.5, "{xs:?}");
}

#[test]
fn text_indent_each_line_still_indents_text_after_a_block() {
    let fx = Fx::new("<div id=d style='width:300px;text-indent:40px each-line'>aa<div style='text-indent:0'>bb</div>cc</div>");
    let t = fx.layout();
    let d = fx.block(&t, "d");
    let xs: Vec<f32> = d.children.iter().filter_map(|c| lines(c).first().and_then(|l| l.first()).map(|f| f.1.x)).collect();
    assert!((xs[2] - 40.0).abs() < 0.5, "{xs:?}");
}

#[test]
fn spaces_around_a_zero_width_space_are_not_collapsed() {
    // "a", space, ZWSP, space, "b": two spaces survive (a normal space run
    // would collapse to one).
    let one = Fx::new("<div id=d style='white-space:nowrap'>a b</div>");
    let two = Fx::new("<div id=d style='white-space:nowrap'>a &#x200B; b</div>");
    let (t1, t2) = (one.layout(), two.layout());
    let end = |fx: &Fx, t: &LayoutTree| lines(fx.block(t, "d"))[0].last().unwrap().1.right();
    let extra = end(&two, &t2) - end(&one, &t1);
    assert!((extra - 12.0).abs() < 0.5, "{extra}");
}

#[test]
fn ideographic_space_at_a_line_end_hangs() {
    // 20px glyphs in a 40px box: the third is a U+3000 that hangs instead of
    // wrapping to a line of its own.
    let fx = Fx::new("<div id=d style='width:max-content;white-space:normal'>xx&#x3000;<br>yy</div>");
    let t = fx.layout();
    let ls = lines(fx.block(&t, "d"));
    assert_eq!(ls.len(), 2, "{ls:?}");
}

#[test]
fn collapsed_space_after_a_nowrap_span_is_a_break_opportunity() {
    // "AA " is unbreakable inside the span, but the space collapsed after it
    // belongs to the wrapping parent: BB goes to the next line.
    let fx = Fx::new("<div id=d style='width:0'><span style='white-space:nowrap'>AA </span> BB</div>");
    let t = fx.layout();
    assert_eq!(lines(fx.block(&t, "d")).len(), 2);
}

#[test]
fn word_spacing_applies_to_no_break_spaces_and_letter_spacing_to_spaces() {
    let a = Fx::new("<div id=d style='white-space:nowrap'>a&nbsp;b</div>");
    let b = Fx::new("<div id=d style='white-space:nowrap;word-spacing:10px'>a&nbsp;b</div>");
    let end = |fx: &Fx| lines(fx.block(&fx.layout(), "d"))[0].last().unwrap().1.right();
    assert!((end(&b) - end(&a) - 10.0).abs() < 0.5);
    let c = Fx::new("<div id=d style='white-space:nowrap;letter-spacing:3px'>a b</div>");
    let d = Fx::new("<div id=d style='white-space:nowrap'>a b</div>");
    // Three characters, the last one's spacing dropped at the line end... the
    // space itself carries its 3px: width grows by two spacings.
    assert!((end(&c) - end(&d) - 6.0).abs() < 0.5, "{} {}", end(&c), end(&d));
}

#[test]
fn forced_word_breaks_keep_grapheme_clusters_whole() {
    let fx = Fx::new("<div id=d style='width:13px;overflow-wrap:break-word'>ae&#x301;bc</div>");
    let t = fx.layout();
    for l in lines(fx.block(&t, "d")) {
        let first = l.first().map(|f| f.0.chars().next().unwrap()).unwrap();
        assert_ne!(first, '\u{301}', "{l:?}");
    }
}

#[test]
fn empty_inline_element_contributes_its_line_height() {
    let fx = Fx::new("<div id=d style='line-height:1'><span style='line-height:5'></span>x</div>");
    let t = fx.layout();
    let h = fx.block(&t, "d").rect.h;
    assert!(h > 80.0, "{h}");
}

#[test]
fn nowrap_span_keeps_an_atomic_inline_on_its_line() {
    // `nowrap` on the inline element holding an inline-block stops a line
    // break before it, including at min-content width.
    let fx = Fx::new("<div id=d style='width:min-content'><span style='white-space:nowrap'>AAAA<b style='display:inline-block;width:30px;height:10px'></b></span></div><div id=w style='width:min-content'><span>AAAA<b style='display:inline-block;width:30px;height:10px'></b></span></div>");
    let t = fx.layout();
    let d = fx.block(&t, "d");
    assert_eq!(d.lines.len(), 1, "nowrap: one line");
    assert!(d.rect.w > 30.0 + 20.0, "width {}", d.rect.w);
    assert_eq!(fx.block(&t, "w").lines.len(), 2, "wrapping holder breaks before the atomic");
}

#[test]
fn atomic_opening_a_nowrap_span_may_still_break_before_it() {
    // The break between two atomics is up to their nearest common ancestor:
    // here the wrapping block, not the `pre` spans around each of them.
    let fx = Fx::new("<div id=d style='width:20px'><span style='white-space:pre'><b style='display:inline-block;width:20px;height:10px'></b></span><span style='white-space:pre'><b style='display:inline-block;width:20px;height:10px'></b></span></div>");
    let t = fx.layout();
    assert_eq!(fx.block(&t, "d").lines.len(), 2);
}

#[test]
fn nested_inline_baselines_accumulate_and_end_at_the_closing_box() {
    let fx = Fx::new("<div id=t>A<span style='vertical-align:6px'>B<span>C</span><span style='vertical-align:3px'>D</span><span style='display:inline-block;width:10px;height:10px'></span></span>E</div>");
    let tree = fx.layout();
    let line = &fx.block(&tree, "t").lines[0];
    let mut shifts = Vec::new();
    for f in &line.fragments {
        match &f.kind {
            FragmentKind::Text { text, .. } => shifts.push((text.as_ref(), (line.baseline - f.baseline).round() as i32)),
            FragmentKind::Box(_) => shifts.push(("atom", (line.baseline - f.rect.bottom()).round() as i32)),
            _ => {}
        }
    }
    assert_eq!(shifts, [("A", 0), ("B", 6), ("C", 6), ("D", 9), ("atom", 6), ("E", 0)]);
}

#[test]
fn nested_inline_baselines_survive_a_plain_span_in_script_text() {
    for align in ["super", "sub", "-6px", "9px"] {
        let fx = Fx::new(&format!("<div id=a>A<span style='vertical-align:{align}'>B</span></div>
            <div id=b>A<span style='vertical-align:{align}'><span>B</span></span></div>"));
        let tree = fx.layout();
        let metrics = |id| {
            let line = &fx.block(&tree, id).lines[0];
            let raised = line.fragments.iter().find(|f| matches!(&f.kind, FragmentKind::Text { text, .. } if text.as_ref() == "B")).unwrap();
            (line.rect.h.round() as i32, (line.baseline - raised.baseline).round() as i32)
        };
        let direct = metrics("a");
        assert_ne!(direct.1, 0, "{align}");
        assert_eq!(direct, metrics("b"), "{align}");
    }
}

#[test]
fn nested_inline_baselines_keep_each_decoration_on_its_own_box() {
    let fx = Fx::new("<div id=t style='text-decoration:underline'>A<span style='vertical-align:6px'><span style='text-decoration:overline'>B<span style='vertical-align:3px'>C</span></span></span></div>");
    let tree = fx.layout();
    let mut offsets = Vec::new();
    for f in &fx.block(&tree, "t").lines[0].fragments {
        if let FragmentKind::Text { text, decoration_info: Some(info), .. } = &f.kind {
            let shifts: Vec<_> = info.list.iter().map(|d| d.metrics.0.round() as i32).collect();
            offsets.push((text.as_ref(), shifts));
        }
    }
    assert_eq!(offsets, [("A", vec![0]), ("B", vec![6,0]), ("C", vec![9,3])]);
}

#[test]
fn text_box_trim_on_an_inline_box_moves_the_edges_of_its_box_not_the_line() {
    let fx = Fx::new(
        "<div id=a><span style='background: red'>x</span></div>\
         <div id=b><span style='background: red; text-box: trim-both cap alphabetic'>x</span></div>\
         <div id=c><span style='background: red; text-box: trim-start cap alphabetic'>x</span></div>",
    );
    let tree = fx.layout();
    let boxed = |id: &str| {
        let b = fx.block(&tree, id);
        let f = b.lines[0].fragments.iter().find(|f| matches!(f.kind, FragmentKind::InlineBox { .. })).expect("span box").rect;
        (b.rect, b.lines[0].rect, Rect::new(f.x, f.y - b.rect.y, f.w, f.h))
    };
    let (a, a_line, a_box) = boxed("a");
    let (b, b_line, b_box) = boxed("b");
    let (_, _, c_box) = boxed("c");
    assert_eq!((a.h, a_line.h), (b.h, b_line.h), "the line box is not affected");
    assert!(b_box.y > a_box.y + 0.5 && b_box.h < a_box.h - 0.5, "{a_box:?} {b_box:?}");
    // Trimming the start only keeps the bottom of the box.
    assert!((c_box.y - b_box.y).abs() < 0.01 && c_box.h > b_box.h + 0.5, "{b_box:?} {c_box:?}");
}

#[test]
fn text_balanced_beside_a_float_of_another_block_keeps_its_line_count() {
    let lines = |wrap: &str| {
        let fx = Fx::new(&format!("<div style='float:left;width:150px;height:200px'></div><div id=d style='width:300px;{wrap}'>aa bb cc dd ee ff gg hh ii jj kk ll</div>"));
        let tree = fx.layout();
        fx.block(&tree, "d").lines.len()
    };
    assert!(lines("") >= 2);
    assert_eq!(lines("text-wrap:balance"), lines(""));
}

#[test]
fn balanced_text_that_fits_beside_a_float_does_not_move_below_it() {
    let rect = |wrap: &str| {
        let fx = Fx::new(&format!("<div style='float:left;font:20px/1 monospace;width:15ch;height:150px'></div><div id=d style='font:20px/1 monospace;width:28ch;{wrap}'>Lorem ipsum dolor sit amet consectetur adipisicing elit.</div>"));
        let tree = fx.layout();
        let d = fx.block(&tree, "d");
        (d.rect.h, d.lines.first().map(|l| l.rect.y))
    };
    assert_eq!(rect("text-wrap:balance"), rect(""));
}
