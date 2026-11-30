//! Focus updates shared by script bindings and embedder input.

use rabbithole_dom::NodeId;

/// A document and its event dispatcher during a focus transition.
pub trait FocusContext {
    fn focused(&mut self) -> Option<NodeId>;
    fn set_focused(&mut self, node: Option<NodeId>);
    fn dispatch_focus_event(&mut self, node: NodeId, related: Option<NodeId>, event_type: &str);
    fn can_focus(&mut self, node: NodeId) -> bool;
}

/// Update focus, allowing event handlers to redirect the transition.
/// Returns whether this transition committed its requested element.
pub fn transition(context: &mut impl FocusContext, target: Option<NodeId>) -> bool {
    let previous = context.focused();
    if previous == target {
        return false;
    }

    if let Some(previous) = previous {
        context.set_focused(None);
        context.dispatch_focus_event(previous, target, "blur");
        let redirected = context.focused().is_some();
        let related = if redirected { None } else { target };
        context.dispatch_focus_event(previous, related, "focusout");
        // Finish the old element's events even when a listener has focused
        // another element and taken over the transition.
        if redirected || context.focused().is_some() {
            return false;
        }
    }

    let Some(target) = target.filter(|&target| context.can_focus(target)) else {
        return false;
    };
    context.set_focused(Some(target));
    context.dispatch_focus_event(target, previous, "focus");
    if context.focused() == Some(target) {
        context.dispatch_focus_event(target, previous, "focusin");
    }
    true
}
