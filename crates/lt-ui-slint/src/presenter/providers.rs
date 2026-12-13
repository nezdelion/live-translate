//! Providers page: rows with effective endpoints next to overrides, the kind picker, the
//! provider form and what a save implies (stop first, approvals after).

use std::collections::BTreeMap;

use lt_engine::api::{ApiError, Draft, KeyInfo, ProviderInfo};
use lt_engine::config::{GEMINI_KIND, Provider};

use super::errors::ErrorMap;
use super::keys::{self, Approval};
use super::profile_form::Catalog;
use super::{ApproveError, optional};

pub const PROVIDER_FIELDS: [&str; 5] = [
    "endpoint",
    "rest_endpoint",
    "model",
    "price_in",
    "price_out",
];

/// Kinds offered for a new provider: those of available instances plus the built-in one.
pub fn kind_choices(providers: &[ProviderInfo]) -> Vec<String> {
    let mut kinds: Vec<String> = providers
        .iter()
        .filter(|p| p.details.is_ok())
        .map(|p| p.provider.kind.clone())
        .collect();
    kinds.push(GEMINI_KIND.to_owned());
    kinds.sort();
    kinds.dedup();
    kinds
}

/// Whether saving `new` over `old` changes where sessions connect.
pub fn endpoints_change(old: &Provider, new: &Provider) -> bool {
    (&old.kind, &old.endpoint, &old.rest_endpoint) != (&new.kind, &new.endpoint, &new.rest_endpoint)
}

/// Keys of provider `id`.
pub fn keys_of<'k>(keys: &'k [KeyInfo], id: &str) -> Vec<&'k KeyInfo> {
    keys.iter().filter(|k| k.provider == id).collect()
}

/// Pre-validates a provider before stopping a running profile; returns `(field, message)` pairs.
pub fn validate_provider(id: &str, provider: &Provider) -> Vec<(&'static str, String)> {
    let mut errors = Vec::new();
    if id.is_empty() || id.chars().count() > 64 || id.chars().any(char::is_control) {
        errors.push((
            "",
            "name must be 1-64 characters without control characters".into(),
        ));
    }
    for (field, price) in [
        ("price_in", provider.price_in),
        ("price_out", provider.price_out),
    ] {
        if !(price.is_finite() && price >= 0.0) {
            errors.push((field, format!("`{field}` must be a number >= 0")));
        }
    }
    if let Some(endpoint) = &provider.endpoint
        && let Err(msg) = check_endpoint(endpoint, "wss", "ws")
    {
        errors.push(("endpoint", msg));
    }
    if let Some(endpoint) = &provider.rest_endpoint
        && let Err(msg) = check_endpoint(endpoint, "https", "http")
    {
        errors.push(("rest_endpoint", msg));
    }
    errors
}

fn check_endpoint(endpoint: &str, secure: &str, plain: &str) -> Result<(), String> {
    let Some((scheme, rest)) = endpoint.split_once("://") else {
        return Err("invalid URL: relative URL without a base".into());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(inner) = host_port.strip_prefix('[') {
        inner.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return Err("invalid URL: empty host".into());
    }
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if scheme.eq_ignore_ascii_case(secure) || (scheme.eq_ignore_ascii_case(plain) && loopback) {
        return Ok(());
    }
    if scheme.eq_ignore_ascii_case(plain) {
        Err(format!(
            "`{plain}://` is allowed only for localhost; API keys would be sent unencrypted"
        ))
    } else {
        Err(format!("must be a `{secure}://` URL"))
    }
}

/// The provider form; overrides are edited as text, empty meaning "default".
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderForm {
    /// Id as loaded; `None` for a new provider.
    pub loaded: Option<String>,
    /// Provider snapshot as loaded; used to check whether another process edited this provider.
    pub loaded_provider: Option<Provider>,
    pub id: String,
    pub kind: String,
    pub endpoint: String,
    pub rest_endpoint: String,
    pub model: String,
    pub price_in: f64,
    pub price_out: f64,
    pub errors: ErrorMap,
    raw_numbers: BTreeMap<String, String>,
}

impl ProviderForm {
    pub fn new_provider() -> Self {
        Self {
            loaded: None,
            loaded_provider: None,
            id: String::new(),
            kind: GEMINI_KIND.to_owned(),
            endpoint: String::new(),
            rest_endpoint: String::new(),
            model: String::new(),
            price_in: 0.0,
            price_out: 0.0,
            errors: ErrorMap::default(),
            raw_numbers: BTreeMap::new(),
        }
    }

    pub fn edit(id: &str, provider: &Provider) -> Self {
        Self {
            loaded: Some(id.to_owned()),
            loaded_provider: Some(provider.clone()),
            id: id.to_owned(),
            kind: provider.kind.clone(),
            endpoint: provider.endpoint.clone().unwrap_or_default(),
            rest_endpoint: provider.rest_endpoint.clone().unwrap_or_default(),
            model: provider.model.clone().unwrap_or_default(),
            price_in: provider.price_in,
            price_out: provider.price_out,
            errors: ErrorMap::default(),
            raw_numbers: BTreeMap::new(),
        }
    }

    pub fn provider(&self) -> Provider {
        Provider {
            kind: self.kind.clone(),
            endpoint: optional(&self.endpoint),
            rest_endpoint: optional(&self.rest_endpoint),
            model: optional(&self.model),
            price_in: self.price_in,
            price_out: self.price_out,
        }
    }

    /// A typed field; a price that does not parse keeps the previous value and is marked.
    pub fn set_text(&mut self, field: &str, value: &str) {
        let slot = match field {
            "id" => {
                value.trim().clone_into(&mut self.id);
                return;
            }
            "endpoint" => &mut self.endpoint,
            "rest_endpoint" => &mut self.rest_endpoint,
            "model" => &mut self.model,
            "price_in" | "price_out" => {
                if let Some(v) = self.errors.number(field, value) {
                    if field == "price_in" {
                        self.price_in = v;
                    } else {
                        self.price_out = v;
                    }
                    self.raw_numbers.remove(field);
                } else {
                    self.raw_numbers.insert(field.to_owned(), value.to_owned());
                }
                return;
            }
            _ => return,
        };
        value.clone_into(slot);
    }

    pub fn price_text(&self, field: &str) -> String {
        if let Some(raw) = self.raw_numbers.get(field) {
            return raw.clone();
        }
        match field {
            "price_in" => self.price_in.to_string(),
            "price_out" => self.price_out.to_string(),
            _ => String::new(),
        }
    }

    pub fn check(&mut self) -> bool {
        self.errors = ErrorMap::default();
        for (field, raw) in &self.raw_numbers {
            self.errors.number(field, raw);
        }
        for (field, message) in validate_provider(&self.id, &self.provider()) {
            if field.is_empty() {
                self.errors.form.push(message);
            } else {
                self.errors
                    .fields
                    .entry(field.to_owned())
                    .or_default()
                    .push(message);
            }
        }
        self.errors.is_empty()
    }

    pub fn refused(&mut self, error: &ApiError) {
        self.errors = ErrorMap::new(
            error,
            &format!("providers.{}", self.id),
            &PROVIDER_FIELDS,
            &[],
        );
    }
}

/// The Providers page: the form, its message, whether the page's config draft is stale
/// (Reload offered; the input stays), and the approvals asked after an endpoint change.
#[derive(Debug, Default)]
pub struct ProviderPage {
    pub form: Option<ProviderForm>,
    /// Config draft pinned to the open form; refreshed only on open, explicit Reload, or
    /// after a successful save.
    pub draft: Option<Draft>,
    generation: u64,
    pub message: String,
    pub stale: bool,
    pub approvals: Vec<Approval>,
}

impl ProviderPage {
    pub fn open(&mut self, form: Option<ProviderForm>) {
        self.open_with_draft(form, None);
    }

    pub fn open_with_draft(&mut self, form: Option<ProviderForm>, draft: Option<Draft>) {
        self.generation += 1;
        self.form = form;
        self.draft = draft;
        self.message.clear();
        self.stale = false;
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Updates the pinned draft when the open form's provider on disk still matches what it loaded.
    pub fn refresh_draft_if_unchanged(&mut self, draft: Option<Draft>, providers: &[ProviderInfo]) {
        if self.stale {
            return;
        }
        let unchanged = self.form.as_ref().is_some_and(|form| {
            let Some(id) = form.loaded.as_deref() else {
                return false;
            };
            let Some(loaded) = form.loaded_provider.as_ref() else {
                return false;
            };
            providers
                .iter()
                .find(|p| p.id == id)
                .is_some_and(|p| &p.provider == loaded)
        });
        if unchanged {
            self.draft = draft;
        }
    }

    /// Before a save through `draft`: the draft, the id as loaded, the id and the provider.
    pub fn begin_save(
        &mut self,
        draft: Option<&Draft>,
    ) -> Option<(Draft, Option<String>, String, Provider)> {
        self.message.clear();
        let form = self.form.as_mut()?;
        if !form.check() {
            return None;
        }
        Some((
            draft?.clone(),
            form.loaded.clone(),
            form.id.clone(),
            form.provider(),
        ))
    }

    /// Before a save using the draft pinned to this form.
    pub fn begin_save_pinned(&mut self) -> Option<(u64, Draft, Option<String>, String, Provider)> {
        let draft = self.draft.clone()?;
        let (draft, old, id, provider) = self.begin_save(Some(&draft))?;
        Some((self.generation, draft, old, id, provider))
    }

    /// The result of saving provider `id` for form `generation`; ignores late replies for
    /// earlier forms.
    pub fn saved_for(
        &mut self,
        generation: u64,
        id: &str,
        result: &Result<bool, ApiError>,
    ) -> bool {
        if self.generation != generation {
            return false;
        }
        self.saved(id, result);
        true
    }

    /// The result of saving provider `id`.
    pub fn saved(&mut self, id: &str, result: &Result<bool, ApiError>) {
        match result {
            Ok(_) => {
                if let Some(form) = self.form.as_mut() {
                    form.loaded = Some(id.to_owned());
                    form.loaded_provider = Some(form.provider());
                    form.errors = ErrorMap::default();
                }
                "Saved.".clone_into(&mut self.message);
                self.stale = false;
            }
            Err(ApiError::StaleDraft) => {
                self.stale = true;
                "The config changed elsewhere; your input is kept. Reload, then save again."
                    .clone_into(&mut self.message);
            }
            Err(e) => {
                if let Some(form) = self.form.as_mut() {
                    form.refused(e);
                }
            }
        }
    }

    pub fn deleted_for(&mut self, generation: u64, result: Result<(), ApiError>) -> bool {
        if self.generation != generation {
            return false;
        }
        match result {
            Ok(()) => self.open(None),
            Err(ApiError::StaleDraft) => {
                self.stale = true;
                "The config changed elsewhere. Reload, then try again."
                    .clone_into(&mut self.message);
            }
            Err(e) => self.message = e.to_string(),
        }
        true
    }

    /// After an endpoint change of `provider`: Approve per key of it, for its new endpoints.
    pub fn ask_approvals(&mut self, provider: &str, catalog: &Catalog) {
        self.approvals = keys_of(&catalog.keys, provider)
            .into_iter()
            .filter_map(|k| keys::approval(k, &catalog.providers).ok())
            .collect();
    }

    /// The result of approving `key`; returns the message to show. An approval that no
    /// longer holds is replaced by the current one, or dropped.
    pub fn approved(&mut self, key: &str, result: Result<Vec<String>, ApproveError>) -> String {
        if !matches!(result, Err(ApproveError::Api(_))) {
            self.approvals.retain(|a| a.key != key);
        }
        match result {
            Ok(warnings) => warnings.join("\n"),
            Err(ApproveError::Changed(now)) => {
                self.approvals.push(now);
                format!(
                    "Key `{key}` or its provider's endpoints changed; check them and approve again."
                )
            }
            Err(ApproveError::Unavailable(why)) => why,
            Err(ApproveError::Api(e)) => e.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use lt_engine::api::ProviderDetails;
    use lt_engine::provider::Endpoints;

    use super::*;

    fn info(id: &str, kind: &str, available: bool) -> ProviderInfo {
        let provider = ProviderForm::new_provider();
        let mut provider = provider.provider();
        provider.kind = kind.into();
        ProviderInfo {
            id: id.into(),
            provider,
            details: if available {
                Ok(ProviderDetails {
                    endpoints: Endpoints {
                        session: "wss://x".into(),
                        rest: None,
                    },
                    model: "m".into(),
                    capabilities: lt_testkit::full_capabilities(),
                })
            } else {
                Err(format!("unknown provider kind `{kind}`"))
            },
        }
    }

    #[test]
    fn the_built_in_kind_is_always_offered() {
        assert_eq!(kind_choices(&[]), [GEMINI_KIND]);
        assert_eq!(
            kind_choices(&[info("old", "retired", false)]),
            [GEMINI_KIND]
        );
        assert_eq!(
            kind_choices(&[info("a", "other", true), info("b", GEMINI_KIND, true)]),
            [GEMINI_KIND, "other"]
        );
    }

    #[test]
    fn a_price_that_does_not_parse_keeps_the_value_and_marks_the_field() {
        let mut form = ProviderForm::new_provider();
        form.set_text("price_out", "inf");
        assert_eq!(form.price_out, 0.0);
        assert_eq!(
            form.errors.field("price_out").as_deref(),
            Some("enter a number")
        );
        form.set_text("price_out", "0.05");
        assert_eq!(form.price_out, 0.05);
        assert!(form.errors.is_empty());
    }

    #[test]
    fn price_only_edits_write_no_endpoint() {
        let mut form = ProviderForm::new_provider();
        form.price_out = 0.05;
        let provider = form.provider();
        assert_eq!((provider.endpoint, provider.rest_endpoint), (None, None));
        let old = ProviderForm::new_provider().provider();
        assert!(!endpoints_change(&old, &form.provider()));
        form.rest_endpoint = "https://proxy.example".into();
        assert!(endpoints_change(&old, &form.provider()));
    }
}
