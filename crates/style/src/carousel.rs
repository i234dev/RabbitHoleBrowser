//! Styles of the CSS carousel pseudo-elements (CSS Overflow 5 §3):
//! `::scroll-marker-group`, `::scroll-marker`, `::column::scroll-marker`
//! and `::scroll-button()`. They are computed in a pass of their own, after
//! the element styles, and only when some rule names one of them.

use crate::cascade::{pseudo_style_by, MatchCtx, Vars};
use crate::computed::ComputedStyle;
use rabbithole_css::selector::{carousel_state as state, ButtonDirection, CarouselPart, CarouselPseudo};
use rabbithole_css::{Declaration, PseudoElement};
use rabbithole_dom::{Document, NodeId};
use std::collections::HashMap;
use std::rc::Rc;

/// The states of carousel pseudo-elements the last layout and the input
/// determined, by originating element and part (a button by its physical
/// direction).
pub type CarouselStates = HashMap<(NodeId, CarouselPart), u16>;

/// The carousel pseudo-element styles of one element.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CarouselStyles {
    /// `::scroll-marker-group`, on the element whose markers it holds.
    pub group: Option<Rc<ComputedStyle>>,
    /// `::scroll-marker`, when its `content` generates it.
    pub marker: Option<Rc<ComputedStyle>>,
    /// The generated `::scroll-button()`s, in the order their boxes come
    /// (block-start, inline-start, inline-end, block-end), each with its
    /// physical direction.
    pub buttons: Vec<(ButtonDirection, Rc<ComputedStyle>)>,
    /// `::column::scroll-marker`: as it is and as the current marker.
    pub column_marker: Option<(Rc<ComputedStyle>, Rc<ComputedStyle>)>,
    /// `scroll-target-group: auto`: the element's links are scroll markers.
    pub target_group: bool,
}

/// The physical directions of block-start, inline-start, inline-end and
/// block-end under the writing mode of `style`.
pub fn button_directions(style: &ComputedStyle) -> [ButtonDirection; 4] {
    use crate::computed::{Direction, WritingMode};
    use ButtonDirection::{Down, Left, Right, Up};
    let rtl = style.direction == Direction::Rtl;
    let (block_start, mut inline_start) = match style.writing_mode {
        WritingMode::HorizontalTb => (Up, Left),
        WritingMode::VerticalRl => (Right, Up),
        WritingMode::VerticalLr if style.writing_sideways => (Left, Down),
        WritingMode::VerticalLr => (Left, Up),
        WritingMode::SidewaysLr => (Left, Down),
    };
    let opposite = |d| match d {
        Up => Down,
        Down => Up,
        Left => Right,
        _ => Left,
    };
    if rtl {
        inline_start = opposite(inline_start);
    }
    [block_start, inline_start, opposite(inline_start), opposite(block_start)]
}

/// The physical direction a `::scroll-button()` argument names on an element
/// of style `style` (`None` for `*`).
pub fn physical_direction(style: &ComputedStyle, direction: ButtonDirection) -> Option<ButtonDirection> {
    let [block_start, inline_start, inline_end, block_end] = button_directions(style);
    Some(match direction {
        ButtonDirection::BlockStart => block_start,
        ButtonDirection::InlineStart => inline_start,
        ButtonDirection::InlineEnd => inline_end,
        ButtonDirection::BlockEnd => block_end,
        ButtonDirection::Any => return None,
        physical => physical,
    })
}

fn declarations(css: &str) -> Vec<Declaration> {
    rabbithole_css::parse_declaration_list(css)
}

/// The user-agent rules of the pseudo-elements, as Blink's: markers look
/// like links, the group is size contained and buttons look like `<button>`.
fn ua_declarations(part: CarouselPart, states: u16) -> Vec<Declaration> {
    let mut css = String::new();
    match part {
        CarouselPart::Marker | CarouselPart::ColumnMarker => {
            css.push_str("color: #0000ee; text-decoration: underline; cursor: pointer;");
        }
        CarouselPart::Group => css.push_str("display: block; contain: size layout;"),
        CarouselPart::Button(_) => {
            css.push_str(
                "display: inline-block; box-sizing: border-box; margin: 0; font-family: sans-serif; font-size: 13.333px; \
                 font-style: normal; font-weight: normal; line-height: normal; letter-spacing: normal; word-spacing: normal; \
                 text-transform: none; text-indent: 0; text-align: center; text-decoration: none; text-shadow: none; \
                 appearance: auto; border: 1px solid ButtonBorder; background-color: ButtonFace; color: ButtonText; \
                 padding: 2px 7px; cursor: default; user-select: none;",
            );
            if states & state::DISABLED != 0 {
                css.push_str("color: rgba(16,16,16,0.3); background-color: rgba(239,239,239,0.3); border-color: rgba(118,118,118,0.3);");
            } else if states & state::ACTIVE != 0 {
                css.push_str("background-color: #f5f5f5; border-color: #8d8d8d;");
            } else if states & state::HOVER != 0 {
                css.push_str("background-color: #e5e5e5; border-color: #4f4f4f;");
            }
        }
        CarouselPart::Column => {}
    }
    if states & state::FOCUS_VISIBLE != 0 {
        css.push_str("outline: 2px solid #101010; outline-offset: 1px;");
    }
    declarations(&css)
}

/// What the cascade of one element's pseudo-elements needs.
pub(crate) struct Origin<'a> {
    pub doc: &'a Document,
    pub node: NodeId,
    pub style: &'a ComputedStyle,
    pub vars: &'a Rc<Vars>,
    pub root_font_size: f32,
}

/// The style of the pseudo-element `part` (a button by its physical
/// direction) in the states `states`.
pub(crate) fn pseudo_style(origin: &Origin<'_>, cx: &MatchCtx<'_, '_, '_>, part: CarouselPart, states: u16) -> ComputedStyle {
    #[cfg(test)]
    tests::CASCADED.with(|c| c.set(c.get() + 1));
    let accept = |p: Option<PseudoElement>| match p {
        Some(PseudoElement::Carousel(CarouselPseudo { part: wanted, states: asked })) => {
            let same = match (wanted, part) {
                (CarouselPart::Button(wanted), CarouselPart::Button(button)) => {
                    physical_direction(origin.style, wanted).is_none_or(|w| w == button)
                }
                _ => wanted == part,
            };
            same && asked & states == asked
        }
        _ => false,
    };
    let ua = ua_declarations(part, states);
    pseudo_style_by(origin.doc, origin.node, origin.style, origin.vars, origin.root_font_size, cx, &accept, &ua, true)
        .map_or_else(|| ComputedStyle::inherit_from(origin.style), |(style, _)| style)
}

#[cfg(test)]
mod tests {
    use super::*;

    rabbithole_tls::thread_local! { pub(super) static CASCADED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }

    /// Rules for these pseudo-elements cost only the elements they match: a
    /// page may carry them for a component it does not show.
    #[test]
    fn only_matched_elements_get_a_cascade_of_their_carousel_pseudo_elements() {
        let css = ".list::scroll-button(*) { color: red } .list::scroll-button(inline-end) { content: 'next' } \
                   .item::scroll-marker { content: '' } .edit .list::scroll-marker { content: 'x' }";
        let run = |body: &str| {
            let doc = rabbithole_html::parse(body);
            let sheet = rabbithole_css::parse_stylesheet(css);
            CASCADED.with(|c| c.set(0));
            let tree = crate::style_tree(&doc, &[sheet], &crate::MediaEnv { width: 1000.0, height: 800.0, screen: true, scripting: true });
            (doc, tree, CASCADED.with(|c| c.get()))
        };
        let plain = "<p><b>a</b><i>b</i></p>".repeat(50);
        let (_, tree, cascaded) = run(&plain);
        assert_eq!((tree.carousel.len(), cascaded), (0, 0));
        let (doc, tree, cascaded) = run(&format!("{plain}<ul class=list><li class=item>a<li>b</ul>"));
        let of = |class: &str| {
            let node = (0..doc.node_count()).find(|&n| doc.element(n).is_some_and(|e| e.attr("class") == Some(class))).unwrap();
            &tree.carousel[&node]
        };
        assert_eq!(tree.carousel.len(), 2);
        assert_eq!(of("list").buttons.iter().map(|(d, _)| *d).collect::<Vec<_>>(), [ButtonDirection::Right]);
        assert!(of("list").marker.is_none() && of("item").marker.is_some());
        // The four buttons of the list and the marker of the item.
        assert_eq!(cascaded, 5);
    }

    /// After each restyle every element is asked about: the thousands of rules it may have
    /// are not listed and sorted for that.
    #[test]
    fn elements_are_asked_about_carousel_rules_only() {
        let css = format!("li::scroll-marker{{content:''}}{}", (0..500).map(|i| format!(".a{i} p{{width:{i}px}}")).collect::<String>());
        let doc = rabbithole_html::parse(&format!("<ul><li>a</ul>{}", "<p>b</p>".repeat(40)));
        let env = crate::MediaEnv { width: 1000.0, height: 800.0, screen: true, scripting: true };
        let sheets = [rabbithole_css::parse_stylesheet(&css)];
        let state = Default::default();
        let opts = crate::StyleOptions { state: &state, resolve_url: &|_, s| Some(s.to_string()), document_base: "" };
        let mut engine = crate::StyleEngine::new(&sheets, &env);
        let tree = engine.full(&doc, &sheets, &opts);
        let lists = || crate::cascade::RULE_LISTS.with(|n| n.get());
        let before = lists();
        let found = engine.carousel_styles(&doc, &opts, &tree, &Default::default());
        assert_eq!(found.len(), 1);
        assert!(lists() - before <= 2, "{} lists of rules", lists() - before);
    }
}
