//! Which tools a session offers (`--tools`), and advice that only names
//! those: a reply never tells the model to call a tool it does not have.

use std::borrow::Cow;

use crate::tools::TOOLS;

/// Some of [`TOOLS`]; all of them by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolSet(u32);

impl Default for ToolSet {
    fn default() -> ToolSet {
        ToolSet((1 << TOOLS.len()) - 1)
    }
}

impl ToolSet {
    /// A comma-separated list of names, as `--tools` takes it.
    pub fn parse(list: &str) -> Result<ToolSet, String> {
        let error = |what: String| format!("--tools: {what}; give a comma-separated list of: {}", TOOLS.join(", "));
        if list.trim().is_empty() {
            return Err(error("the list is empty".into()));
        }
        let mut set = ToolSet(0);
        for name in list.split(',').map(str::trim) {
            let at = TOOLS.iter().position(|tool| *tool == name).ok_or_else(|| error(format!("unknown tool `{name}`")))?;
            if set.0 & (1 << at) != 0 {
                return Err(error(format!("`{name}` is repeated")));
            }
            set.0 |= 1 << at;
        }
        if !set.has("open") && !set.has("tabs") {
            return Err(error("the list needs `open` (or `tabs`), or no page can be loaded".into()));
        }
        Ok(set)
    }

    pub fn has(self, name: &str) -> bool {
        TOOLS.iter().position(|tool| *tool == name).is_some_and(|at| self.0 & (1 << at) != 0)
    }

    /// The names, always in the order of [`TOOLS`].
    pub fn names(self) -> Vec<&'static str> {
        TOOLS.iter().copied().filter(|tool| self.has(tool)).collect()
    }

    /// Refuse a tool that exists but is not offered. Every call goes through
    /// here, also the steps of a batch.
    pub fn check(self, name: &str) -> Result<(), String> {
        if TOOLS.contains(&name) && !self.has(name) {
            return Err(format!("tool not enabled: {name} (enabled: {})", self.names().join(", ")));
        }
        Ok(())
    }

    /// Text that advises `tool`: empty when the tool is not offered.
    pub(crate) fn hint(self, tool: &str, text: &'static str) -> &'static str {
        if self.has(tool) { text } else { "" }
    }

    /// The pieces of advice whose tool is offered.
    pub(crate) fn hints(self, advice: &[(&str, &'static str)]) -> Vec<&'static str> {
        advice.iter().filter(|(tool, _)| self.has(tool)).map(|(_, text)| *text).collect()
    }

    /// Reword the advice written deep in the code, where the set is not at
    /// hand ([`FIXED`]). Page content, between its fences, is not touched.
    pub(crate) fn reword(self, text: String) -> String {
        let rules: Vec<_> = FIXED.iter().filter(|(tool, from, _)| !self.has(tool) && text.contains(from)).collect();
        if rules.is_empty() {
            return text;
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let (ours, page) = rest.split_at(rest.find("⟦page ").unwrap_or(rest.len()));
            let mut ours = Cow::Borrowed(ours);
            for (_, from, to) in &rules {
                if ours.contains(from) { ours = ours.replace(from, to).into(); }
            }
            out.push_str(&ours);
            let (page, after) = page.split_at(page.find("⟦/page ").unwrap_or(page.len()));
            out.push_str(page);
            rest = after;
        }
        out
    }
}

/// Fixed phrases of errors: the tool they name, and what to say without it.
const FIXED: &[(&str, &str, &str)] = &[
    ("snapshot", "take a new snapshot", "get new refs"),
    ("snapshot", "Take a new snapshot", "Get new refs"),
    ("snapshot", "take a snapshot to get current refs", "get current refs first"),
    ("click", "use submit or click", "use submit"),
    ("fill", "list forms with fill (no values)", "get current refs first"),
    ("find", crate::tools::SEARCH_BY_WORDS, ""),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_checked_and_keeps_the_catalogue_order() {
        let set = ToolSet::parse("click, snapshot,read,find,open").unwrap();
        assert_eq!(set.names(), ["open", "snapshot", "read", "find", "click"]);
        assert_eq!(ToolSet::parse(&TOOLS.join(",")).unwrap(), ToolSet::default());
        assert_eq!(ToolSet::default().names(), TOOLS);
        for (list, what) in [("", "empty"), (" ", "empty"), ("open,nope", "unknown tool `nope`"), ("open,,read", "unknown tool ``"), ("Open", "unknown tool `Open`"), ("open,read,open", "`open` is repeated"), ("read,find", "needs `open`"), ("batch", "needs `open`")] {
            let error = ToolSet::parse(list).unwrap_err();
            assert!(error.contains(what) && error.contains(&TOOLS.join(", ")), "{list:?}: {error}");
        }
    }

    #[test]
    fn rewording_leaves_page_content_and_the_full_set_alone() {
        let text = "Take a new snapshot.\n⟦page 1⟧\nbutton \"take a new snapshot\" ⟦not visible yet⟧\n⟦/page 1⟧\nX; take a new snapshot";
        assert_eq!(ToolSet::default().reword(text.into()), text);
        assert_eq!(ToolSet::parse("open,find").unwrap().reword(text.into()),
            "Get new refs.\n⟦page 1⟧\nbutton \"take a new snapshot\" ⟦not visible yet⟧\n⟦/page 1⟧\nX; get new refs");
    }
}
