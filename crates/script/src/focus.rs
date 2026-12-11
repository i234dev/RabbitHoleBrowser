//! Focus updates shared by script bindings and embedder input.

use rabbithole_dom::NodeId;

/// How an element focus change affects the selected browsing context.
#[derive(Clone, Copy)]
pub enum FocusUpdate {
    /// Clear the old local element as part of a transition.
    ClearElement,
    /// Select this document as the focused browsing context.
    ActivateContext,
    /// Complete the local transition while keeping another context selected.
    KeepContext,
}

/// A document and its event dispatcher during a focus transition.
pub trait FocusContext {
    fn focused(&mut self) -> Option<NodeId>;
    fn focused_context(&mut self) -> Option<u64>;
    fn focus_is_in_descendant(&mut self) -> bool;
    fn set_focused(&mut self, node: Option<NodeId>, update: FocusUpdate);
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

    let mut context_after_clear = None;
    let previous_in_descendant = previous.is_some() && context.focus_is_in_descendant();
    if let Some(previous) = previous {
        let update = if target.is_some() {
            FocusUpdate::ClearElement
        } else {
            FocusUpdate::ActivateContext
        };
        context.set_focused(None, update);
        context_after_clear = context.focused_context();
        if !previous_in_descendant {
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
    }

    let Some(target) = target.filter(|&target| context.can_focus(target)) else {
        return false;
    };
    let update = if context_after_clear.is_some() && context.focused_context() != context_after_clear {
        FocusUpdate::KeepContext
    } else {
        FocusUpdate::ActivateContext
    };
    let related = if previous_in_descendant { None } else { previous };
    context.set_focused(Some(target), update);
    context.dispatch_focus_event(target, related, "focus");
    if context.focused() == Some(target) {
        context.dispatch_focus_event(target, related, "focusin");
    }
    true
}
