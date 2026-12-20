//! Only accept the profile settings we can enforce on every lookup.
use serde::{Deserialize, Deserializer, Serialize};
use tp_contract::error::{bad_request, ErrorBody};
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

    // Check on import and before use, without making one malformed legacy
    // endpoint prevent deserialization of the entire saved catalog.
    pub(crate) fn validate_endpoints(&self) -> Result<(), ErrorBody> {
        for url in &self.servers {
            if url.as_str().len() > 8192 {
                return Err(bad_request("DoH server URL exceeds 8192 bytes"));
            }
            if url
                .domain()
                .is_some_and(|name| rustls_pki_types::DnsName::try_from(name).is_err())
            {
                return Err(bad_request("Invalid DoH server hostname"));
            }
        }
        Ok(())
    }

    pub(crate) fn url_bytes(&self) -> usize {
        self.servers.iter().map(|url| url.as_str().len()).sum()
    }

    pub(crate) fn needs_hostname(&self) -> bool {
        self.servers.iter().any(|url| url.domain().is_some())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String")]
enum QueryStrategy {
    #[default]
    #[serde(rename = "UseIP")]
    UseIp,
}

impl TryFrom<String> for QueryStrategy {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "UseIP" => Ok(Self::UseIp),
            _ => Err("Expected queryStrategy UseIP"),
        }
    }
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
