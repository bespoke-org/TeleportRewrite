//! Read the same local GeoSite and GeoIP lists as the session core. Only
//! Xray evaluates IP ranges: the checker never resolves a name to an address.
use bytes::Bytes;
use prost::Message;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

// Both lists are repeated length-delimited groups with a country_code field.
// Keep slices of the file, not hundreds of thousands of allocated domain strings.
#[derive(Message)]
struct List {
    #[prost(bytes = "bytes", repeated, tag = "1")]
    groups: Vec<Bytes>,
}

#[derive(Message)]
struct Header {
    #[prost(string, tag = "1")]
    code: String,
}

#[derive(Message)]
struct Network {
    #[prost(message, repeated, tag = "2")]
    ranges: Vec<Cidr>,
}

#[derive(Message)]
struct Cidr {
    #[prost(bytes = "bytes", tag = "1")]
    address: Bytes,
    #[prost(uint32, tag = "2")]
    prefix: u32,
}

impl Network {
    fn valid(data: Bytes) -> bool {
        Self::decode(data).is_ok_and(|group| {
            !group.ranges.is_empty()
                && group.ranges.iter().all(|cidr| {
                    matches!(cidr.address.len(), 4 | 16)
                        && cidr.prefix <= cidr.address.len() as u32 * 8
                })
        })
    }
}

#[derive(Message)]
struct Site {
    #[prost(message, repeated, tag = "2")]
    domains: Vec<Domain>,
}

#[derive(Message)]
struct Domain {
    #[prost(int32, tag = "1")]
    kind: i32,
    #[prost(string, tag = "2")]
    value: String,
}

struct SiteData {
    bytes: Bytes,
    valid: OnceLock<bool>,
}

impl SiteData {
    fn new(bytes: Bytes) -> Self {
        Self {
            bytes,
            valid: OnceLock::new(),
        }
    }
}

#[derive(Default)]
pub struct GeoData {
    dir: Option<PathBuf>,
    sites: OnceLock<HashMap<String, SiteData>>,
    ips: OnceLock<HashSet<String>>,
}

impl GeoData {
    pub fn for_binary(binary: &Path) -> Self {
        Self {
            dir: crate::process::asset_dir(binary),
            ..Self::default()
        }
    }

    fn read(&self, name: &str) -> Option<HashMap<String, Bytes>> {
        let data = std::fs::read(self.dir.as_ref()?.join(name)).ok()?;
        let list = List::decode(Bytes::from(data)).ok()?;
        list.groups
            .into_iter()
            .map(|bytes| {
                let group = Header::decode(bytes.clone()).ok()?;
                Some((group.code.to_ascii_lowercase(), bytes))
            })
            .collect()
    }

    fn networks(&self) -> &HashSet<String> {
        self.ips.get_or_init(|| {
            self.read("geoip.dat")
                .unwrap_or_default()
                .into_iter()
                .filter_map(|(name, bytes)| Network::valid(bytes).then_some(name))
                .collect()
        })
    }

    pub fn has_ip(&self, code: &str) -> bool {
        self.networks().contains(&code.to_ascii_lowercase())
    }

    fn sites(&self) -> &HashMap<String, SiteData> {
        self.sites.get_or_init(|| {
            self.read("geosite.dat")
                .unwrap_or_default()
                .into_iter()
                .map(|(name, bytes)| (name, SiteData::new(bytes)))
                .collect()
        })
    }

    fn site(&self, code: &str) -> Option<&SiteData> {
        self.sites().get(&code.to_ascii_lowercase())
    }

    pub fn has_site(&self, code: &str) -> bool {
        self.site(code).is_some_and(|group| {
            *group.valid.get_or_init(|| {
                Site::decode(group.bytes.clone()).is_ok_and(|site| {
                    !site.domains.is_empty()
                        && site
                            .domains
                            .iter()
                            .all(|e| (0..=3).contains(&e.kind) && !e.value.is_empty())
                })
            })
        })
    }

    /// None means an unavailable list or an entry we cannot evaluate safely.
    pub fn site_matches(&self, code: &str, domain: &str) -> Option<bool> {
        let site = Site::decode(self.site(code)?.bytes.clone()).ok()?;
        let mut miss = (!site.domains.is_empty()).then_some(false);
        for entry in site.domains {
            let value = entry.value.as_str();
            let hit = match entry.kind {
                0 => Some(domain.contains(&value.to_ascii_lowercase())),
                // Only Xray can guarantee the semantics of its regular expressions.
                1 => None,
                2 => Some(
                    domain.eq_ignore_ascii_case(value)
                        || domain
                            .strip_suffix(&value.to_ascii_lowercase())
                            .is_some_and(|p| p.ends_with('.')),
                ),
                3 => Some(domain.eq_ignore_ascii_case(value)),
                _ => None,
            };
            match hit {
                Some(true) => return Some(true),
                Some(false) => (),
                None => miss = None,
            }
        }
        miss
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(entries: &[(i32, &str)]) -> GeoData {
        let site = Site {
            domains: entries
                .iter()
                .map(|&(kind, value)| Domain {
                    kind,
                    value: value.to_owned(),
                })
                .collect(),
        };
        let geo = GeoData::default();
        geo.sites.get_or_init(|| {
            HashMap::from([(
                "example".into(),
                SiteData::new(Bytes::from(site.encode_to_vec())),
            )])
        });
        geo
    }

    #[test]
    fn plain_full_and_suffix_matches_respect_label_boundaries() {
        let geo = fixture(&[(0, "needle"), (2, "Example.TEST"), (3, "only.test")]);
        for hit in [
            "aneedle.test",
            "example.test",
            "sub.example.test",
            "only.test",
        ] {
            assert_eq!(geo.site_matches("EXAMPLE", hit), Some(true), "{hit}");
        }
        for miss in [
            "cdn.test",
            "other.cdn1.test",
            "notexample.test",
            "sub.only.test",
        ] {
            assert_eq!(geo.site_matches("Example", miss), Some(false), "{miss}");
        }
    }

    #[test]
    fn data_without_usable_entries_is_not_eligible_for_approval() {
        assert!(!fixture(&[]).has_site("example"));
        assert!(!fixture(&[(3, "")]).has_site("example"));
        assert!(!fixture(&[(9, "bad.test")]).has_site("example"));
        assert!(fixture(&[(2, "good.test")]).has_site("Example"));
        assert!(!Network::valid(Bytes::new()));
        for (size, prefix, valid) in [
            (4, 32, true),
            (4, 33, false),
            (5, 32, false),
            (16, 128, true),
            (16, 129, false),
        ] {
            let group = Network {
                ranges: vec![Cidr {
                    address: Bytes::from(vec![0; size]),
                    prefix,
                }],
            };
            assert_eq!(Network::valid(group.encode_to_vec().into()), valid);
        }
    }

    #[test]
    fn missing_or_unsupported_data_never_produces_a_definite_miss() {
        for entry in [(1, "^match"), (99, "unknown")] {
            let geo = fixture(&[entry, (3, "yes.test")]);
            assert_eq!(geo.site_matches("missing", "a.test"), None);
            assert_eq!(geo.site_matches("example", "a.test"), None);
            assert_eq!(geo.site_matches("example", "yes.test"), Some(true));
        }
    }
}
