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

use crate::core::{Error, Provider, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// Position in the file, counted from 1; used to remove the entry.
    #[serde(skip)]
    pub number: usize,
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
            self.line.as_deref().unwrap_or("").trim().to_lowercase(),
            self.operator.as_deref().unwrap_or("").trim().to_lowercase(),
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
    for (i, mut e) in file.avoid.into_iter().enumerate() {
        e.number = i + 1;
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

fn storage(e: impl std::fmt::Display) -> Error {
    Error::AvoidList(e.to_string())
}
fn file_path() -> Result<PathBuf> {
    path().ok_or_else(|| storage("No avoid list location: set ROUTING_AVOID_LIST or HOME."))
}
fn read(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(storage(format!("Could not read {}: {e}", path.display()))),
    }
}
/// Writes the file in one step, so readers never see half of it.
fn write(path: &Path, text: &str) -> Result<()> {
    let fail = |e: std::io::Error| storage(format!("Could not write {}: {e}", path.display()));
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    std::fs::write(&tmp, text).map_err(fail)?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        fail(e)
    })
}
fn describe(e: &Entry) -> Value {
    let mut v = json!({"number":e.number,"line":e.line,"operator":e.operator,"mode":e.mode,
        "provider":e.provider,"route_id":e.route_id,"reason":e.reason});
    if let Some(obj) = v.as_object_mut() {
        obj.retain(|_, v| !v.is_null());
    }
    v
}
fn listing(list: &AvoidList) -> Value {
    let mut v = json!({"avoided": list.entries.iter().map(describe).collect::<Vec<_>>()});
    if !list.problems.is_empty() {
        v["problems"] = json!(list.problems);
    }
    v
}
fn document(path: &Path) -> Result<toml_edit::DocumentMut> {
    read(path)?.parse().map_err(|e: toml_edit::TomlError| {
        storage(format!(
            "{} is not valid TOML, so it was not changed. Fix or remove it first: {}",
            path.display(),
            e.message()
        ))
    })
}

/// The avoid list as numbered entries, with any problems in the file.
pub fn list_at(path: &Path) -> Result<Value> {
    Ok(listing(&parse(&read(path)?, &path.display().to_string())))
}
pub fn list() -> Result<Value> {
    list_at(&file_path()?)
}

/// Adds an entry after checking it like the loader does. Comments and
/// formatting in the file are kept.
pub fn add_at(path: &Path, mut entry: Entry) -> Result<Value> {
    let clean = |s: Option<String>| s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    entry.line = clean(entry.line);
    entry.operator = clean(entry.operator);
    entry.mode = clean(entry.mode).map(|m| m.to_lowercase());
    entry.route_id = clean(entry.route_id);
    entry.reason = entry.reason.trim().to_owned();
    if entry.line.is_none() && entry.operator.is_none() && entry.route_id.is_none() {
        return Err(Error::InvalidInput(
            "Give a line, an operator or a route_id, as shown in route results.".into(),
        ));
    }
    if entry.reason.is_empty() {
        return Err(Error::InvalidInput(
            "Give the reason the user avoids this line.".into(),
        ));
    }
    let mut doc = document(path)?;
    let current = parse(&doc.to_string(), &path.display().to_string());
    let same = |a: &Entry| a.key() == entry.key() && a.provider == entry.provider;
    if let Some(dup) = current.entries.iter().find(|a| same(a)) {
        return Err(Error::InvalidInput(format!(
            "This line is already avoided as entry {}.",
            dup.number
        )));
    }
    let tables = doc
        .entry("avoid")
        .or_insert(toml_edit::Item::ArrayOfTables(Default::default()))
        .as_array_of_tables_mut()
        .ok_or_else(|| {
            storage("The avoid list's `avoid` key is not a list of [[avoid]] tables.")
        })?;
    let mut t = toml_edit::Table::new();
    for (k, v) in [
        ("line", &entry.line),
        ("operator", &entry.operator),
        ("mode", &entry.mode),
        ("route_id", &entry.route_id),
    ] {
        if let Some(v) = v {
            t[k] = toml_edit::value(v.as_str());
        }
    }
    if let Some(p) = entry.provider {
        t["provider"] = toml_edit::value(match p {
            Provider::Digitransit => "digitransit",
            Provider::Imtakt => "imtakt",
            Provider::Transitous => "transitous",
        });
    }
    t["reason"] = toml_edit::value(entry.reason.as_str());
    tables.push(t);
    let text = doc.to_string();
    write(path, &text)?;
    let list = parse(&text, &path.display().to_string());
    let mut v = listing(&list);
    v["added"] = list.entries.last().map(describe).unwrap_or(Value::Null);
    Ok(v)
}
pub fn add(entry: Entry) -> Result<Value> {
    add_at(&file_path()?, entry)
}

/// Removes entry `number` (as listed). Comments and formatting are kept.
pub fn remove_at(path: &Path, number: usize) -> Result<Value> {
    let mut doc = document(path)?;
    let before = parse(&doc.to_string(), &path.display().to_string());
    let tables = doc
        .get_mut("avoid")
        .and_then(toml_edit::Item::as_array_of_tables_mut)
        .filter(|t| (1..=t.len()).contains(&number))
        .ok_or_else(|| {
            Error::InvalidInput(format!(
                "There is no avoid list entry {number}; list the entries first."
            ))
        })?;
    tables.remove(number - 1);
    let text = doc.to_string();
    write(path, &text)?;
    let mut v = listing(&parse(&text, &path.display().to_string()));
    if let Some(e) = before.entries.iter().find(|e| e.number == number) {
        v["removed"] = describe(e);
    }
    Ok(v)
}
pub fn remove(number: usize) -> Result<Value> {
    remove_at(&file_path()?, number)
}
