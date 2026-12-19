//! Only accept the profile settings we can enforce on every lookup.
use serde::{Deserialize, Deserializer, Serialize};
use url::Url;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DnsPolicy {
    #[serde(deserialize_with = "servers")]
    servers: Vec<Url>,
    #[serde(default)]
    query_strategy: QueryStrategy,
}

impl DnsPolicy {
    pub fn into_servers(self) -> Vec<Url> {
        self.servers
    }

    pub(crate) fn needs_hostname(&self) -> bool {
        self.servers.iter().any(|url| url.domain().is_some())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum QueryStrategy {
    #[default]
    #[serde(rename = "UseIP")]
    UseIp,
}

fn servers<'de, D: Deserializer<'de>>(de: D) -> Result<Vec<Url>, D::Error> {
    use serde::de::Error;
    #[derive(Deserialize)]
    #[serde(untagged, deny_unknown_fields)]
    enum Server {
        Plain(Url),
        Object { address: Url },
    }
    let servers = Vec::<Server>::deserialize(de)?;
    if !(1..=2).contains(&servers.len()) {
        return Err(D::Error::custom("Expected one or two DoH servers"));
    }
    servers
        .into_iter()
        .map(|server| {
            let (Server::Plain(url) | Server::Object { address: url }) = server;
            if url.scheme() != "https"
                || url.host().is_none()
                || url.port() == Some(0)
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
            {
                return Err(D::Error::custom("Invalid DoH endpoint"));
            }
            Ok(url)
        })
        .collect()
}
