//! TCP rule precedence for startup, live replacements and HTTPS predictions.

mod compile;
mod local;
mod predict;
#[cfg(test)]
mod tests;

pub(crate) use local::{add, remove, validate_saved};
pub(crate) use predict::depends_on_ip;
use tp_contract::error::{bad_request, ErrorBody};
use tp_contract::model::{
    KillSwitch, LocalRule, Route, RouteDecision, RoutingSource, RuleKind, RunMode, TcpAction,
    TcpMatch, TcpRule,
};
use tp_xray::GeoData;
use url::Host;

/// Owned inputs so neither catalog nor settings needs to be locked during
/// Geo lookups, compilation, or a call to the running core.
pub(crate) struct Policy {
    source: Option<RoutingSource>,
    provider: Vec<TcpRule>,
    local: Vec<LocalRule>,
    protected: bool,
    mode: RunMode,
}

impl crate::Shared {
    pub(super) async fn routing_policy(&self, mode: RunMode, active: Option<KillSwitch>) -> Policy {
        let catalog = self.catalog.lock().await;
        let settings = self.settings.lock().await;
        Policy::from_saved(&catalog, &settings, mode, active)
    }
}

impl Policy {
    pub(crate) fn from_saved(
        catalog: &crate::Catalog,
        settings: &tp_settings::Settings,
        mode: RunMode,
        active: Option<KillSwitch>,
    ) -> Self {
        let (source, provider) = catalog.active_policy().unzip();
        // Only a prediction outside the active session uses the saved preference.
        let enabled = active.map_or(settings.kill_switch, |state| state != KillSwitch::Off);
        Self {
            source,
            provider: provider.unwrap_or_default().into_owned(),
            local: settings.local_rules.clone(),
            protected: mode == RunMode::Tun && enabled,
            mode,
        }
    }

    pub(crate) fn validate_groups(&self, geo: &GeoData) -> Result<(), ErrorBody> {
        local::validate_local_groups(&self.local, geo)?;
        validate_groups(&self.provider, geo)
    }

    pub(crate) fn compile(&self) -> Vec<TcpRule> {
        compile::compile(&self.local, &self.provider, self.protected)
    }

    pub(crate) fn predict(&self, domain: &str, geo: &GeoData) -> RouteDecision {
        let mut decision = predict::predict(
            domain,
            &self.local,
            &self.provider,
            self.protected,
            geo,
            self.mode == RunMode::Tun,
        );
        decision.source = self.source.clone();
        decision
    }
}

pub(crate) fn normalize(domain: &str) -> Result<String, ErrorBody> {
    let invalid = || {
        bad_request(
            "Enter a domain name such as example.com, without a URL, IP address or wildcard",
        )
    };
    // Host handles IDNA and non-decimal IP spellings, but also decodes URL escapes.
    if domain.contains('%') {
        return Err(invalid());
    }
    let Ok(Host::Domain(mut name)) = Host::parse(domain.trim()) else {
        return Err(invalid());
    };
    if name.ends_with('.') {
        name.pop();
    }
    if name.len() > 253
        || name.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(invalid());
    }
    Ok(name)
}

pub(crate) fn route(action: TcpAction) -> Route {
    match action {
        TcpAction::Portal => Route::SelectedProxy,
        TcpAction::Direct | TcpAction::DirectIp => Route::Direct,
        TcpAction::Block | TcpAction::BlockHttp => Route::Block,
    }
}

pub(crate) fn target(raw: &str) -> (RuleKind, &str) {
    match raw.split_once(':') {
        Some(("full", name)) => (RuleKind::Exact, name),
        Some(("domain", name)) => (RuleKind::Subdomains, name),
        Some(("geosite", name)) => (RuleKind::Geosite, name),
        _ => (RuleKind::Contains, raw),
    }
}

// Do not save an unusable policy or drop an unsupported exception from it.
pub(crate) fn validate_groups(rules: &[TcpRule], geo: &GeoData) -> Result<(), ErrorBody> {
    for rule in rules {
        let supported = match &rule.matcher {
            TcpMatch::Domains(names) => names.iter().all(|name| {
                name.strip_prefix("geosite:")
                    .is_none_or(|code| geo.has_site(code))
            }),
            TcpMatch::Ips(ips) => ips.iter().all(|ip| {
                ip.strip_prefix("geoip:")
                    .is_none_or(|code| geo.has_ip(code))
            }),
            TcpMatch::BitTorrent => true,
        };
        if !supported {
            return Err(bad_request("A GeoSite or GeoIP group is missing from the installed Xray data. Choose another set or turn off provider rules.")
                .with_detail(serde_json::json!({"reason":"missing_provider_group"})));
        }
    }
    Ok(())
}
