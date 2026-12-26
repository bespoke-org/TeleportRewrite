use std::fmt::Write;

use tp_contract::error::{internal, ErrorBody};
use tp_contract::model::{
    Capability, LocalKind, LocalRule, ProviderRule, ProviderSource, Route, RouteDecision,
    RoutingSource, RuleKind, RuleOrigin, RunMode, SubscriptionId,
};
use tp_contract::protocol::{Request, Response};
use tp_ipc::Client;

use crate::{
    args::{LocalKindArg, RouteArg},
    ipc::{request_ok, unexpected},
    output::{clean, diagnostic_label},
    portals, print_json, subscriptions, LocalRuleArgs, Options, RoutingCommand, RoutingTarget,
    LABEL_TIMEOUT,
};

const SCOPE: &str = "New TCP connections on any portal use rule changes immediately. Existing connections may keep their route. With rules active, VPN mode blocks UDP/443 to encourage TCP fallback.";
const DIRECT_RISK: &str = "Direct connections expose your IP address. With the VPN kill switch on, Direct uses the tunnel instead. Local proxy mode has no kill switch.";

impl From<RoutingTarget> for RoutingSource {
    fn from(target: RoutingTarget) -> Self {
        Self {
            id: SubscriptionId::new(target.id),
            fetched_at_ms: target.revision,
            policy: target.policy,
        }
    }
}

impl From<LocalKindArg> for LocalKind {
    fn from(kind: LocalKindArg) -> Self {
        match kind {
            LocalKindArg::Exact => Self::Exact,
            LocalKindArg::Subdomains => Self::Subdomains,
            LocalKindArg::Geosite => Self::Geosite,
            LocalKindArg::Geoip => Self::Geoip,
            LocalKindArg::Ip => Self::Ip,
            LocalKindArg::Cidr => Self::Cidr,
        }
    }
}

impl From<LocalRuleArgs> for LocalRule {
    fn from(args: LocalRuleArgs) -> Self {
        Self {
            kind: if args.include_subdomains {
                LocalKind::Subdomains
            } else {
                args.kind.into()
            },
            target: args.target,
            route: match args.route {
                RouteArg::SelectedProxy => Route::SelectedProxy,
                RouteArg::Direct => Route::Direct,
                RouteArg::Block => Route::Block,
            },
        }
    }
}

pub(super) async fn run(opts: &Options, command: RoutingCommand) -> Result<(), ErrorBody> {
    let client;
    match command {
        RoutingCommand::Get => {
            client = opts.open(Some(Capability::GetRouting), &[]).await?;
            show(&client, opts).await?;
        }
        RoutingCommand::Preview(target) => {
            client = opts.open(Some(Capability::ListProviderRules), &[]).await?;
            let preview = preview(&client, target.into()).await?;
            if opts.json {
                print_json(&preview)?;
            } else {
                print!("{preview}");
            }
        }
        RoutingCommand::Approve(target) => {
            client = opts.open(Some(Capability::SetRoutingSource), &[]).await?;
            let source = Some(target.into());
            request_ok(&client, Request::SetRoutingSource { source }).await?;
            opts.confirm(format_args!("Provider rules approved. {SCOPE}"))?;
        }
        RoutingCommand::Off => {
            client = opts.open(Some(Capability::SetRoutingSource), &[]).await?;
            request_ok(&client, Request::SetRoutingSource { source: None }).await?;
            opts.confirm(format_args!(
                "Provider rules off. Local rules still apply. {SCOPE}"
            ))?;
        }
        RoutingCommand::Add(args) => {
            client = opts.open(Some(Capability::AddLocalRule), &[]).await?;
            let rule = args.into();
            request_ok(&client, Request::AddLocalRule { rule }).await?;
            opts.confirm(format_args!("Local rule added. {SCOPE}"))?;
        }
        RoutingCommand::Remove(args) => {
            client = opts.open(Some(Capability::RemoveLocalRules), &[]).await?;
            let rules = vec![args.into()];
            request_ok(&client, Request::RemoveLocalRules { rules }).await?;
            opts.confirm(format_args!("Local rule removed. {SCOPE}"))?;
        }
        RoutingCommand::Check { domain, proxy } => {
            client = opts.open(Some(Capability::CheckDomain), &[]).await?;
            let mode = if proxy { RunMode::Proxy } else { RunMode::Tun };
            let reply = client
                .request(Request::CheckDomain { domain, mode })
                .await?;
            let Response::DomainCheck { decision } = reply else {
                return Err(unexpected("routing check"));
            };
            if opts.json {
                print_json(&decision)?;
            } else {
                println!("{}", decision_text(&decision, mode));
            }
        }
    }
    client.close().await;
    Ok(())
}

#[derive(serde::Serialize)]
struct Source {
    #[serde(flatten)]
    provider: ProviderSource,
    name: String,
}

async fn show(client: &Client, opts: &Options) -> Result<(), ErrorBody> {
    let Response::Routing {
        sources,
        local_rules,
        sources_omitted,
        unconfirmed,
    } = client.request(Request::GetRouting).await?
    else {
        return Err(unexpected("routing get"));
    };
    let labels = if !sources.is_empty() && client.supports(Capability::Subscriptions) {
        tokio::time::timeout(LABEL_TIMEOUT, subscriptions::list(client, true))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    } else {
        vec![]
    };
    let names = portals::source_names(&labels);
    let sources: Vec<_> = sources
        .into_iter()
        .map(|mut provider| {
            let name = names
                .get(&provider.source.id)
                .map_or("Subscription", String::as_str);
            provider.portal = provider
                .portal
                .map(|label| diagnostic_label(&label).to_owned());
            Source {
                provider,
                name: diagnostic_label(name).to_owned(),
            }
        })
        .collect();
    if opts.json {
        return print_json(&serde_json::json!({
            "sources": sources,
            "local_rules": local_rules,
            "sources_omitted": sources_omitted,
            "unconfirmed": unconfirmed,
        }));
    }
    if unconfirmed {
        println!(
            "Warning: Active rules unconfirmed. Reconnect to apply the saved rules shown below."
        );
    } else {
        println!("{SCOPE}");
    }
    if sources_omitted {
        println!("Too many provider sets to display. Only the selected set is shown.");
    }
    if sources.iter().any(|s| s.provider.selected) {
        println!("Provider rules");
    } else {
        println!("Provider rules: Off");
    }
    for Source { provider, name } in &sources {
        let marker = if provider.selected {
            "Selected"
        } else {
            "Available"
        };
        let portal = provider
            .portal
            .as_deref()
            .map_or_else(String::new, |p| format!(" · {}", clean(p)));
        println!(
            "  {marker}  {name}{portal}\n    {}",
            flags(&provider.source)
        );
    }
    if !sources.is_empty() {
        println!("Review a set with `tp routing preview` and the flags above.");
    }
    println!(
        "Local rules (checked before provider rules): {}",
        local_rules.len()
    );
    if local_rules.len() > 1 {
        println!("Priority: exact domain, longest domain suffix, IP, longest CIDR prefix, GeoSite, GeoIP. Within each group type, the first match wins.");
    }
    for rule in &local_rules {
        println!(
            "  {} · {} · {}",
            route_label(rule.route),
            kind_label(rule.kind.into()),
            clean(&rule.target)
        );
    }
    if local_rules.iter().any(|rule| rule.route == Route::Direct) {
        println!("{DIRECT_RISK}");
    }
    Ok(())
}

fn flags(source: &RoutingSource) -> String {
    format!(
        "--id {} --revision {} --policy {}",
        clean(source.id.as_str()),
        source.fetched_at_ms,
        source.policy
    )
}

#[derive(serde::Serialize)]
pub(super) struct Preview {
    source: RoutingSource,
    rules: Vec<ProviderRule>,
    total: u32,
    warning: Option<&'static str>,
}

// Never offer approval for a partial preview, even when the last page fails.
pub(super) async fn preview(client: &Client, source: RoutingSource) -> Result<Preview, ErrorBody> {
    let mut all = Vec::new();
    let mut expected = None;
    loop {
        let request = Request::ListProviderRules {
            source: source.clone(),
            offset: all.len() as u32,
        };
        let Response::ProviderRules { rules, total } = client.request(request).await? else {
            return Err(unexpected("routing preview"));
        };
        if expected.is_some_and(|n| n != total)
            || all.len() + rules.len() > total as usize
            || (rules.is_empty() && all.len() < total as usize)
        {
            return Err(internal(
                "Incomplete provider rules. Run `tp routing get` and review again.",
            ));
        }
        expected = Some(total);
        all.extend(rules);
        if all.len() == total as usize {
            let warning = all
                .iter()
                .any(|r| r.route == Route::Direct)
                .then_some(DIRECT_RISK);
            return Ok(Preview {
                source,
                rules: all,
                total,
                warning,
            });
        }
    }
}

impl std::fmt::Display for Preview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(
            f,
            "Provider rules ({})  {}",
            self.total,
            flags(&self.source)
        )?;
        writeln!(f, "{SCOPE}")?;
        for (i, rule) in self.rules.iter().enumerate() {
            writeln!(
                f,
                "  {}. {} · {} · {}",
                i + 1,
                route_label(rule.route),
                kind_label(rule.kind),
                clean(&rule.target)
            )?;
        }
        if let Some(warning) = self.warning {
            writeln!(f, "{warning}")?;
        }
        writeln!(f, "To use this set, run `tp routing approve` with the same --id, --revision and --policy.")
    }
}

fn route_label(route: Route) -> &'static str {
    match route {
        Route::SelectedProxy => "Selected proxy",
        Route::Direct => "Direct",
        Route::Block => "Block",
    }
}

fn kind_label(kind: RuleKind) -> &'static str {
    match kind {
        RuleKind::Exact => "Exact name",
        RuleKind::Subdomains => "Domain and subdomains",
        RuleKind::Contains => "Name contains",
        RuleKind::Geosite => "GeoSite group",
        RuleKind::Geoip => "GeoIP group",
        RuleKind::Ip => "IP address",
        RuleKind::Cidr => "IP range",
        RuleKind::Protocol => "Protocol",
    }
}

pub(super) fn decision_text(decision: &RouteDecision, mode: RunMode) -> String {
    let mode = match mode {
        RunMode::Proxy => "local proxy",
        RunMode::Tun => "VPN",
    };
    let scope = format!("{mode} · HTTPS over TCP/443 · no DNS");
    let origin = match decision.origin {
        RuleOrigin::DependsOnIp => {
            return format!(
                "{scope} · Depends on IP\n  The destination IP address can change the route."
            )
        }
        RuleOrigin::Xray => "Active Xray rules (exact rule unavailable)",
        RuleOrigin::Local => "Local rule",
        RuleOrigin::Provider => "Provider rule",
        RuleOrigin::Default => "Default",
        RuleOrigin::Unknown if decision.route.is_some() => "Multiple possible matches",
        RuleOrigin::Unknown => {
            return format!(
                "{scope} · Unknown\n  Could not predict the HTTPS route from this hostname."
            )
        }
    };
    let route = decision.route.map_or("Unknown", route_label);
    let mut text = format!("{scope} · {route}\n  Source  {origin}");
    if let Some(target) = &decision.matched {
        write!(text, " · {}", clean(target)).unwrap();
    }
    if let Some(route) = decision.overrides {
        write!(text, "\n  Overrides provider route: {}", route_label(route)).unwrap();
    }
    if decision.protected {
        text.push_str("\n  The VPN kill switch sends Direct traffic through the tunnel.");
    }
    text
}
