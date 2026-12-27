//! Lists to choose from, and Slint models that change only where their content does: a new
//! model would close an open list and lose the focus.

use lt_engine::api::KeyInfo;
use lt_engine::config::Tier;
use lt_engine::ports::Endpoint;
use lt_engine::provider::Language;
use slint::{Model, ModelRc, SharedString, VecModel};

use super::ui::Options;
use crate::texts::Texts;

/// Values with what the user reads for them.
pub struct Choice<T> {
    /// `None`: a prompt to choose, or a value that is not offered.
    items: Vec<(Option<T>, String)>,
    index: usize,
}

impl<T: Clone + PartialEq> Choice<T> {
    /// `missing` names a `current` value that is not among `items`.
    fn new(t: &Texts, items: Vec<(T, String)>, current: Option<&T>, missing: String) -> Self {
        let found = items.iter().position(|(value, _)| Some(value) == current);
        let mut items: Vec<_> = items.into_iter().map(|(v, name)| (Some(v), name)).collect();
        if found.is_none() {
            let name = current.map_or_else(|| t.choose.to_owned(), |_| missing);
            items.insert(0, (None, name));
        }
        Self {
            items,
            index: found.unwrap_or(0),
        }
    }

    pub fn map<U>(self, to: fn(T) -> U) -> Choice<U> {
        let items = self.items.into_iter();
        Choice {
            items: items.map(|(value, name)| (value.map(to), name)).collect(),
            index: self.index,
        }
    }

    pub fn value(&self, index: i32) -> Option<T> {
        let index = usize::try_from(index).ok()?;
        self.items.get(index)?.0.clone()
    }

    /// For Slint; `old` is what it shows now.
    pub fn options(&self, old: Option<&Options>) -> Options {
        let names = self.items.iter().map(|(_, name)| name.into());
        Options {
            names: strings(old.map(|o| &o.names), names.collect()),
            index: i32::try_from(self.index).unwrap_or(0),
        }
    }
}

pub fn strings(
    old: Option<&ModelRc<SharedString>>,
    new: Vec<SharedString>,
) -> ModelRc<SharedString> {
    match old {
        Some(old) if old.iter().eq(new.iter().cloned()) => old.clone(),
        _ => ModelRc::new(VecModel::from(new)),
    }
}

/// `new` as a model: the one shown now, changed in place, when there is one.
pub fn list<T: Clone + PartialEq + 'static>(shown: ModelRc<T>, new: Vec<T>) -> ModelRc<T> {
    let Some(model) = shown.as_any().downcast_ref::<VecModel<T>>() else {
        return ModelRc::new(VecModel::from(new));
    };
    while model.row_count() > new.len() {
        model.remove(model.row_count() - 1);
    }
    for (i, item) in new.into_iter().enumerate() {
        match model.row_data(i) {
            Some(old) if old == item => {}
            Some(_) => model.set_row_data(i, item),
            None => model.push(item),
        }
    }
    shown
}

/// Indexes of the `names` that contain what the user typed, those that start with it first.
pub fn find(names: &ModelRc<SharedString>, typed: &str) -> ModelRc<i32> {
    let plain = |text: &str| text.trim().to_lowercase().replace('ё', "е");
    let typed = plain(typed);
    let mut found: Vec<(bool, i32)> = (0..)
        .zip(names.iter())
        .filter_map(|(i, name)| {
            let at = plain(&name).find(&typed)?;
            Some((at > 0, i))
        })
        .collect();
    found.sort_unstable();
    ModelRc::new(VecModel::from_iter(found.into_iter().map(|(_, i)| i)))
}

pub fn languages(t: &Texts, offered: &[Language], current: Option<&str>) -> Choice<String> {
    let mut items: Vec<_> = offered
        .iter()
        .map(|l| (l.code.clone(), t.language_name(&l.code, &l.name)))
        .collect();
    items.sort_by(|(_, a), (_, b)| a.cmp(b));
    let missing = current.map(|code| t.language_name(code, code));
    let current = current.map(str::to_owned);
    Choice::new(t, items, current.as_ref(), missing.unwrap_or_default())
}

pub fn devices(
    t: &Texts,
    offered: &[Endpoint],
    current: Option<&String>,
    missing: String,
) -> Choice<String> {
    let items = offered
        .iter()
        .map(|e| (e.name.clone(), e.description.clone()));
    Choice::new(t, items.collect(), current, missing)
}

/// Outputs with the system one first, which is `None`.
pub fn outputs(
    t: &Texts,
    offered: &[Endpoint],
    current: Option<&String>,
    missing: String,
) -> Choice<Option<String>> {
    let system = (None, t.system_output.to_owned());
    let real = offered
        .iter()
        .map(|e| (Some(e.name.clone()), e.description.clone()));
    let items = std::iter::once(system).chain(real);
    Choice::new(t, items.collect(), Some(&current.cloned()), missing)
}

pub fn keys(t: &Texts, offered: &[KeyInfo], current: Option<&str>) -> Choice<String> {
    let kind = |tier| match tier {
        Tier::Free => t.free_short,
        Tier::Paid => t.paid_short,
    };
    let name = |k: &KeyInfo| format!("{} ({})", k.name, kind(k.tier));
    let items = offered.iter().map(|k| (k.name.clone(), name(k)));
    let current = current.map(str::to_owned);
    let missing = current.clone().unwrap_or_default();
    Choice::new(t, items.collect(), current.as_ref(), missing)
}

pub fn plain(t: &Texts, offered: &[String], current: Option<&String>) -> Choice<String> {
    let items = offered.iter().map(|name| (name.clone(), name.clone()));
    Choice::new(t, items.collect(), current, String::new())
}
