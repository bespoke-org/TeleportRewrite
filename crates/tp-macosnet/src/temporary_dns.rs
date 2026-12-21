//! Lab build only. A supplemental default can coexist with physical resolvers.
//! Publishing it proves neither resolver selection nor absence of fallback.

use system_configuration::{
    core_foundation::{
        array::CFArray,
        base::{CFType, TCFType},
        dictionary::CFDictionary,
        number::CFNumber,
        string::CFString,
    },
    dynamic_store::{SCDynamicStore, SCDynamicStoreBuilder},
    sys::dynamic_store::SCDynamicStoreAddTemporaryValue,
};
use tp_contract::error::{bad_request, ErrorBody, ErrorCode};

/// Dropping the last reference closes this session. Never delete a key by name,
/// since another writer might have replaced its value.
pub struct DnsRegistration {
    _store: SCDynamicStore,
}

// SAFETY: this private store has no callbacks, run loop or thread-local context.
// After publication the sole owner can only move it and release it with CFRelease.
unsafe impl Send for DnsRegistration {}

fn resolver(servers: &[String]) -> Result<(CFString, CFDictionary<CFString, CFType>), ErrorBody> {
    let [address] = servers else {
        return Err(bad_request("Expected one tunnel DNS address"));
    };
    let ip = address
        .parse::<std::net::IpAddr>()
        .map_err(|_| bad_request("Invalid tunnel DNS address"))?;
    let key = format!("State:/Network/Service/{}/DNS", uuid::Uuid::new_v4());
    let dns = CFDictionary::from_CFType_pairs(&[
        (
            CFString::new("ServerAddresses"),
            CFArray::from_CFTypes(&[CFString::new(&ip.to_string())]).as_CFType(),
        ),
        (
            CFString::new("SupplementalMatchDomains"),
            CFArray::from_CFTypes(&[CFString::new("")]).as_CFType(),
        ),
        (
            CFString::new("SupplementalMatchOrders"),
            CFArray::from_CFTypes(&[CFNumber::from(1000)]).as_CFType(),
        ),
    ]);
    Ok((CFString::new(&key), dns))
}

pub(crate) fn publish(servers: &[String]) -> Result<DnsRegistration, ErrorBody> {
    let (key, dns) = resolver(servers)?;
    let failed = || ErrorBody::new(ErrorCode::Io, "Could not register temporary tunnel DNS");
    let store = SCDynamicStoreBuilder::new("Teleport DNS trial")
        .build()
        .ok_or_else(failed)?;
    // SAFETY: these references remain alive for the call. Add rejects an existing key.
    let added = unsafe {
        SCDynamicStoreAddTemporaryValue(
            store.as_concrete_TypeRef(),
            key.as_concrete_TypeRef(),
            dns.as_CFTypeRef(),
        )
    };
    if added == 0 {
        return Err(failed());
    }
    Ok(DnsRegistration { _store: store })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn each_commit_has_a_private_service_with_one_supplemental_default() {
        for address in ["1.1.1.1", "1.0.0.1", "2606:4700:4700::1111"] {
            let servers = [address.to_owned()];
            let (key, value) = resolver(&servers).unwrap();
            assert_ne!(key, resolver(&servers).unwrap().0);
            let name = key.to_string();
            let id = name
                .strip_prefix("State:/Network/Service/")
                .unwrap()
                .strip_suffix("/DNS")
                .unwrap();
            assert!(uuid::Uuid::parse_str(id).is_ok());
            assert_eq!(value.len(), 3);
            let field = |key: &str| value.get(CFString::new(key)).clone();
            assert_eq!(
                field("ServerAddresses"),
                CFArray::from_CFTypes(&[CFString::new(address)]).as_CFType()
            );
            assert_eq!(
                field("SupplementalMatchDomains"),
                CFArray::from_CFTypes(&[CFString::new("")]).as_CFType()
            );
            assert_eq!(
                field("SupplementalMatchOrders"),
                CFArray::from_CFTypes(&[CFNumber::from(1000)]).as_CFType()
            );
        }
        assert!(resolver(&[]).is_err());
        assert!(resolver(&["example.invalid".into()]).is_err());
        assert!(resolver(&["1.1.1.1".into(), "1.0.0.1".into()]).is_err());
    }
}
