//! The avoid list: transit lines the user prefers not to use, each with a
//! reason. Routes that use one are kept but marked with the reason.
//!
//! The list is a TOML file that is read again for every route request, so
//! edits take effect immediately:
//!
//! ```toml
//! [[avoid]]
//! line = "650"                # line name as shown in route results
//! operator = "Matkahuolto"    # optional, case-insensitive part of the operator name
//! mode = "bus"                # optional, a leg mode as shown in route results
//! provider = "digitransit"    # optional: digitransit, imtakt or transitous
//! route_id = "MATKA:22779"    # optional provider route ID, as shown in route results
//! reason = "Long-distance coach, no space for a pram"
//! ```
//!
//! Every given field must match. An entry needs a line, an operator or a
//! route ID.

use crate::core::Provider;
use serde::Deserialize;
use serde_json::Value;
use std::path::PathBuf;

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub line: Option<String>,
    pub operator: Option<String>,
    pub mode: Option<String>,
    pub provider: Option<Provider>,
    pub route_id: Option<String>,
    pub reason: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    avoid: Vec<Entry>,
}

/// A loaded avoid list and the problems found while loading it.
#[derive(Clone, Debug, Default)]
pub struct AvoidList {
    pub entries: Vec<Entry>,
    pub problems: Vec<String>,
}

fn same(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

impl Entry {
    /// The key under which provider IDs resolved for this entry are cached.
    pub fn key(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.line.as_deref().unwrap_or(""),
            self.operator.as_deref().unwrap_or("").to_lowercase(),
            self.mode.as_deref().unwrap_or("").to_lowercase(),
            self.route_id.as_deref().unwrap_or(""),
        )
    }
    pub fn applies_to(&self, provider: Provider) -> bool {
        self.provider.is_none_or(|p| p == provider)
    }
    pub fn line_matches(&self, line: &str) -> bool {
        self.line.as_deref().is_none_or(|l| same(l, line))
    }
    pub fn operator_matches(&self, operator: Option<&str>) -> bool {
        self.operator.as_deref().is_none_or(|o| {
            operator.is_some_and(|name| name.to_lowercase().contains(&o.trim().to_lowercase()))
        })
    }
    pub fn mode_matches(&self, mode: &str) -> bool {
        self.mode.as_deref().is_none_or(|m| same(m, mode))
    }
    /// Whether a normalised transit leg (as in route results) uses this entry's line.
    pub fn matches(&self, provider: Provider, leg: &Value) -> bool {
        let text = |k: &str| leg.get(k).and_then(Value::as_str);
        let mode = text("mode").unwrap_or("");
        if matches!(mode, "walk" | "bicycle" | "bike" | "car" | "") || !self.applies_to(provider) {
            return false;
        }
        if let Some(id) = &self.route_id
            && text("route_id") != Some(id.trim())
        {
            return false;
        }
        if self.line.is_some() && !text("route").is_some_and(|l| self.line_matches(l)) {
            return false;
        }
        self.operator_matches(text("operator")) && self.mode_matches(mode)
    }
}

/// The avoid list path: `ROUTING_AVOID_LIST`, else
/// `$XDG_CONFIG_HOME/unified-routing-mcp/avoid.toml`, else
/// `~/.config/unified-routing-mcp/avoid.toml`.
pub fn path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("ROUTING_AVOID_LIST").filter(|p| !p.is_empty()) {
        return Some(p.into());
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(config.join("unified-routing-mcp").join("avoid.toml"))
}

/// Parses an avoid list. Invalid entries are skipped and reported.
pub fn parse(text: &str, origin: &str) -> AvoidList {
    let file: File = match toml::from_str(text) {
        Ok(f) => f,
        Err(e) => {
            return AvoidList {
                entries: Vec::new(),
                problems: vec![format!(
                    "The avoid list {origin} could not be read, so no lines are marked: {}",
                    e.message()
                )],
            };
        }
    };
    let mut list = AvoidList::default();
    for (i, e) in file.avoid.into_iter().enumerate() {
        let blank = |s: &Option<String>| s.as_deref().is_none_or(|s| s.trim().is_empty());
        if blank(&e.line) && blank(&e.operator) && blank(&e.route_id) {
            list.problems.push(format!(
                "Avoid list entry {} has no line, operator or route_id and is ignored.",
                i + 1
            ));
        } else if e.reason.trim().is_empty() {
            list.problems.push(format!(
                "Avoid list entry {} has no reason and is ignored.",
                i + 1
            ));
        } else {
            list.entries.push(e);
        }
    }
    list
}

/// Reads the avoid list. A missing file is an empty list.
pub fn load() -> AvoidList {
    let Some(path) = path() else {
        return AvoidList::default();
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => parse(&text, &path.display().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => AvoidList::default(),
        Err(e) => AvoidList {
            entries: Vec::new(),
            problems: vec![format!(
                "The avoid list {} could not be read, so no lines are marked: {e}",
                path.display()
            )],
        },
    }
}

/// Adds `avoid_warnings` to every itinerary that uses an avoided line and
/// returns how many were marked.
pub fn mark(list: &AvoidList, provider: Provider, itineraries: &mut [Value]) -> usize {
    let mut marked = 0;
    for it in itineraries {
        let mut warnings = Vec::new();
        if let Some(legs) = it["legs"].as_array() {
            for leg in legs {
                if let Some(e) = list.entries.iter().find(|e| e.matches(provider, leg)) {
                    let text = |k: &str| leg.get(k).and_then(Value::as_str);
                    let mut what = format!(
                        "Uses {} {}",
                        text("mode").unwrap_or("line"),
                        text("route").unwrap_or("?")
                    );
                    if let Some(op) = text("operator") {
                        what.push_str(&format!(" ({op})"));
                    }
                    warnings.push(Value::String(format!(
                        "{what}, which is on the avoid list: {}",
                        e.reason.trim()
                    )));
                }
            }
        }
        if !warnings.is_empty() {
            it["avoid_warnings"] = Value::Array(warnings);
            marked += 1;
        }
    }
    marked
}
