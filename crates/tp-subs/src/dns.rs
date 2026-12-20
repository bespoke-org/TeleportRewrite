//! Only accept the profile settings we can enforce on every lookup.
use serde::{Deserialize, Deserializer, Serialize};
use tp_contract::error::{bad_request, ErrorBody};
use url::Url;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DnsPolicy {
    #[serde(deserialize_with = "servers")]
    servers: Vec<Url>,
    #[serde(default = "use_ip", deserialize_with = "query_strategy")]
    query_strategy: String,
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
}

fn use_ip() -> String {
    "UseIP".into()
}

fn query_strategy<'de, D: Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    let strategy = String::deserialize(de)?;
    if strategy != "UseIP" {
        return Err(serde::de::Error::custom("Expected queryStrategy UseIP"));
    }
    Ok(strategy)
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
