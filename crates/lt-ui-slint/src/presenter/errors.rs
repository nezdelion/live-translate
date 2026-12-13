//! Engine errors placed on form fields, field groups or the whole form.

use std::collections::BTreeMap;

use lt_engine::api::ApiError;

/// Messages by where they show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ErrorMap {
    /// By field path relative to the form, for example `A.speed` or `endpoint`.
    pub fields: BTreeMap<String, Vec<String>>,
    /// By group, for example direction `A`.
    pub groups: BTreeMap<String, Vec<String>>,
    pub form: Vec<String>,
}

impl ErrorMap {
    /// Places every validation error under `prefix.` (matched as a whole, so names with
    /// dots work) on a known field or group; everything else goes to the form.
    pub fn new(error: &ApiError, prefix: &str, fields: &[&str], groups: &[&str]) -> Self {
        let mut map = Self::default();
        let ApiError::Invalid(errors) = error else {
            map.form.push(error.to_string());
            return map;
        };
        for e in errors {
            let rest = e
                .path
                .strip_prefix(prefix)
                .and_then(|r| r.strip_prefix('.'));
            let message = e.message.clone();
            match rest {
                Some(rest) if fields.contains(&rest) => {
                    map.fields.entry(rest.to_owned()).or_default().push(message);
                }
                Some(rest) => {
                    let group = rest.split('.').next().unwrap_or(rest);
                    if groups.contains(&group) {
                        map.groups
                            .entry(group.to_owned())
                            .or_default()
                            .push(message);
                    } else {
                        map.form.push(e.to_string());
                    }
                }
                None if e.path == prefix => map.form.push(message),
                None => map.form.push(e.to_string()),
            }
        }
        map
    }

    /// A number typed into field `path`: the finite value, or `None` with an error on the
    /// field until the text parses.
    pub fn number(&mut self, path: &str, text: &str) -> Option<f64> {
        let value = text.trim().parse().ok().filter(|v: &f64| v.is_finite());
        if value.is_some() {
            self.fields.remove(path);
        } else {
            self.fields
                .insert(path.to_owned(), vec!["enter a number".into()]);
        }
        value
    }

    pub fn field(&self, path: &str) -> Option<String> {
        self.fields.get(path).map(|m| m.join("\n"))
    }

    pub fn group(&self, group: &str) -> Option<String> {
        self.groups.get(group).map(|m| m.join("\n"))
    }

    pub fn is_empty(&self) -> bool {
        self.fields.is_empty() && self.groups.is_empty() && self.form.is_empty()
    }
}
