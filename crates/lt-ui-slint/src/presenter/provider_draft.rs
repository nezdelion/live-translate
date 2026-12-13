//! Provider edits through the engine's config draft: only the `[providers.<id>]` table of
//! the draft text changes; the draft goes back with its original revision.

use lt_engine::config::Provider;
use toml_edit::{DocumentMut, Item, Table, value};

fn parse(text: &str) -> Result<DocumentMut, String> {
    text.parse::<DocumentMut>()
        .map_err(|e| format!("the config draft is not valid TOML: {e}"))
}

fn providers(doc: &mut DocumentMut) -> Result<&mut Table, String> {
    let item = doc.entry("providers").or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    if let Some(inline) = item.as_inline_table() {
        let mut table = inline.clone().into_table();
        table.set_implicit(true);
        *item = Item::Table(table);
    }
    item.as_table_mut()
        .ok_or_else(|| "`providers` is not a table".to_owned())
}

fn set(table: &mut Table, field: &str, text: Option<&str>) {
    match text {
        Some(text) => {
            table.insert(field, value(text));
        }
        None => {
            table.remove(field);
        }
    }
}

/// Adds provider `id`, or updates it in place (keeping the order and the other keys of its
/// table), renaming it from `old` first when the id changed. Refuses to overwrite another
/// existing provider or edit one that no longer exists.
pub fn put(text: &str, old: Option<&str>, id: &str, provider: &Provider) -> Result<String, String> {
    let mut doc = parse(text)?;
    let providers = providers(&mut doc)?;
    let mut table = match old {
        None => {
            if providers.contains_key(id) {
                return Err(format!("provider `{id}` already exists"));
            }
            Table::new()
        }
        Some(old_id) => {
            if old_id != id && providers.contains_key(id) {
                return Err(format!("provider `{id}` already exists"));
            }
            match providers.remove(old_id) {
                Some(Item::Table(table)) => table,
                Some(Item::Value(toml_edit::Value::InlineTable(inline))) => inline.into_table(),
                Some(_) => return Err(format!("`providers.{old_id}` is not a table")),
                None => return Err(format!("provider `{old_id}` does not exist")),
            }
        }
    };
    table.insert("kind", value(provider.kind.as_str()));
    set(&mut table, "endpoint", provider.endpoint.as_deref());
    set(
        &mut table,
        "rest_endpoint",
        provider.rest_endpoint.as_deref(),
    );
    set(&mut table, "model", provider.model.as_deref());
    table.insert("price_in", value(provider.price_in));
    table.insert("price_out", value(provider.price_out));
    providers.insert(id, Item::Table(table));
    Ok(doc.to_string())
}

/// Deletes provider `id`; refused while keys use it, naming them.
pub fn remove(text: &str, id: &str) -> Result<String, String> {
    let mut doc = parse(text)?;
    let keys: Vec<String> =
        doc.get("keys")
            .and_then(Item::as_table_like)
            .map_or_else(Vec::new, |keys| {
                keys.iter()
                    .filter(|(_, k)| k.get("provider").and_then(Item::as_str) == Some(id))
                    .map(|(name, _)| format!("`{name}`"))
                    .collect()
            });
    if !keys.is_empty() {
        return Err(format!(
            "cannot delete provider `{id}`: keys {} use it",
            keys.join(", ")
        ));
    }
    providers(&mut doc)?.remove(id);
    Ok(doc.to_string())
}

/// The top-level `last_profile` of the draft.
pub fn last_profile(text: &str) -> Option<String> {
    parse(text)
        .ok()?
        .get("last_profile")
        .and_then(Item::as_str)
        .map(str::to_owned)
}
