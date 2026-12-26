use serde_json::{json, Map, Value};
use tp_contract::error::ErrorBody;
use tp_contract::model::{Route, TcpAction, TcpMatch, TcpRule};

use super::{serialize, TunConfigInputs, DIRECT_TAG, TUN_TAG};

/// The session's immutable routing inputs. No proxy credentials or previous TCP rules are needed.
#[derive(Clone)]
pub struct LiveRouting {
    inbound: &'static str,
    sees_tls_name: bool,
    dns_rules: Vec<Value>,
    portal: Value,
    balancers: Option<Value>,
    direct_ip: String,
    block: String,
    block_http: String,
}

impl LiveRouting {
    pub(super) fn new(
        inbound: &'static str,
        sees_tls_name: bool,
        dns_rules: Vec<Value>,
        portal: Value,
        balancers: Option<&Value>,
        prefix: char,
    ) -> Self {
        Self {
            inbound,
            sees_tls_name,
            dns_rules,
            portal,
            balancers: balancers.cloned(),
            direct_ip: format!("{prefix}-direct-ip"),
            block: format!("{prefix}-block-none"),
            block_http: format!("{prefix}-block-http"),
        }
    }

    /// Whether the TUN inbound can use a visible TLS server name for routing.
    /// A SOCKS request can supply a hostname independently of sniffing.
    pub fn sees_tls_name(&self) -> bool {
        self.sees_tls_name
    }

    /// TestRoute may advance a balancer's selection even without opening a connection.
    pub fn is_group(&self) -> bool {
        self.balancers.is_some()
    }

    /// The second freedom outbound, excluded alongside [`DIRECT_TAG`] from proxy traffic counters.
    pub fn direct_ip_tag(&self) -> &str {
        &self.direct_ip
    }

    /// Map TestRoute's outbound to the effective route. Group member tags are provider-defined,
    /// so compare the exact tags chosen for this session rather than a prefix or suffix.
    pub fn route_for_tag(&self, tag: &str) -> Route {
        if tag == DIRECT_TAG || tag == self.direct_ip {
            Route::Direct
        } else if tag == self.block || tag == self.block_http {
            Route::Block
        } else {
            Route::SelectedProxy
        }
    }

    /// Complete replacement document for `xray api adrules` on stdin, not an incremental append.
    pub fn replacement(&self, rules: &[TcpRule]) -> Result<String, ErrorBody> {
        let mut root = Map::new();
        root.insert("routing".into(), self.render(rules));
        serialize(root)
    }

    // RoutingService can't add outbounds. Install every possible action before the first rule edit.
    pub(super) fn add_outbounds(
        &self,
        outbounds: &mut Vec<Value>,
        tun: Option<&TunConfigInputs>,
        uses_xray_dns: bool,
    ) {
        for tag in [DIRECT_TAG, &self.direct_ip] {
            let mut direct = json!({"tag":tag, "protocol":"freedom", "settings":{}});
            if let Some(tun) = tun {
                direct["streamSettings"]["sockopt"]["interface"] = json!(tun.physical_interface);
            }
            // Managed DNS must never fall back to the system resolver, for either direct action.
            if uses_xray_dns {
                direct["streamSettings"]["sockopt"]["domainStrategy"] = json!("ForceIP");
            } else if tag == self.direct_ip {
                direct["streamSettings"]["sockopt"]["domainStrategy"] = json!("UseIP");
            }
            outbounds.push(direct);
        }
        for (tag, response) in [(&self.block, "none"), (&self.block_http, "http")] {
            outbounds.push(json!({
                "tag":tag, "protocol":"blackhole", "settings":{"response":{"type":response}}
            }));
        }
    }

    pub(super) fn render(&self, policy: &[TcpRule]) -> Value {
        let mut rules = self.dns_rules.clone();
        if self.inbound == TUN_TAG && !policy.is_empty() {
            // Let HTTP/3 clients retry over TCP, where the domain rules apply.
            rules.push(json!({
                "type":"field","inboundTag":[TUN_TAG],"network":"udp","port":443,
                "outboundTag":self.block
            }));
        }
        for rule in policy {
            let mut field = json!({"type":"field","inboundTag":[self.inbound],"network":"tcp"});
            match &rule.matcher {
                TcpMatch::Domains(domains) => field["domain"] = json!(domains),
                TcpMatch::Ips(ips) => field["ip"] = json!(ips),
                TcpMatch::BitTorrent => field["protocol"] = json!(["bittorrent"]),
            }
            match rule.action {
                TcpAction::Portal => {
                    let key = if self.is_group() {
                        "balancerTag"
                    } else {
                        "outboundTag"
                    };
                    field[key] = self.portal[key].clone();
                }
                TcpAction::Direct => field["outboundTag"] = json!(DIRECT_TAG),
                TcpAction::DirectIp => field["outboundTag"] = json!(self.direct_ip),
                TcpAction::Block => field["outboundTag"] = json!(self.block),
                TcpAction::BlockHttp => field["outboundTag"] = json!(self.block_http),
            }
            rules.push(field);
        }
        rules.push(self.portal.clone());
        section(rules, self.balancers.as_ref())
    }
}

pub(super) fn section(rules: Vec<Value>, balancers: Option<&Value>) -> Value {
    let mut routing = json!({"domainStrategy":"IPIfNonMatch"});
    routing["rules"] = Value::Array(rules);
    if let Some(balancers) = balancers {
        routing["balancers"] = balancers.clone();
    }
    routing
}
