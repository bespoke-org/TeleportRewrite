//! Parse and validate strings supplied by callers.
//!
//! Validate interface names, CIDRs and service names before using values passed from the daemon over IPC in
//! privileged command arguments.

use tp_contract::error::{bad_request, ErrorBody};

use crate::model::Cidr;

/// Interface names allow only ASCII letters and digits, as in utun4 and en0. Reject separators, whitespace,
/// shell metacharacters and option prefixes.
pub fn validate_interface_name(name: &str) -> Result<(), ErrorBody> {
    let ok =
        !name.is_empty() && name.len() <= 32 && name.bytes().all(|b| b.is_ascii_alphanumeric());
    if !ok {
        return Err(bad_request(format!("Invalid interface name: {name}")));
    }
    Ok(())
}

/// Network service names may contain common separators and spaces, as in Wi-Fi or USB 10/100/1000 LAN.
/// Reject tabs and newlines.
pub fn validate_service_name(name: &str) -> Result<(), ErrorBody> {
    let ok = !name.is_empty()
        && name.len() <= 128
        && name.chars().all(|c| c.is_ascii() && !c.is_ascii_control());
    if !ok {
        return Err(bad_request(format!("Invalid service name: {name}")));
    }
    Ok(())
}

/// Parse CIDR strings into a Vec<Cidr>. Any invalid entry rejects the entire list.
pub fn parse_cidrs(items: &[String]) -> Result<Vec<Cidr>, ErrorBody> {
    items.iter().map(|s| Cidr::parse(s)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_parses_v4_and_v6() {
        assert_eq!(Cidr::parse("198.18.0.1/15").unwrap().prefix, 15);
        assert_eq!(Cidr::parse("0.0.0.0/1").unwrap().prefix, 1);
        assert_eq!(Cidr::parse("::/1").unwrap().prefix, 1);
        assert_eq!(Cidr::parse("fe80::/10").unwrap().prefix, 10);
    }

    #[test]
    fn cidr_rejects_bad_input() {
        assert!(Cidr::parse("198.18.0.1").is_err());
        assert!(Cidr::parse("198.18.0.1/33").is_err());
        assert!(Cidr::parse("::/129").is_err());
        assert!(Cidr::parse("not-an-ip/24").is_err());
        assert!(Cidr::parse("198.18.0.1/x").is_err());
    }

    #[test]
    fn network_normalizes_host_bits() {
        let c = Cidr::parse("198.18.99.7/15").unwrap();
        assert_eq!(c.network().to_string(), "198.18.0.0");
        let host = Cidr::parse("34.135.247.136/32").unwrap();
        assert_eq!(host.network().to_string(), "34.135.247.136");
    }

    #[test]
    fn netmask_v4_matches_prefix() {
        assert_eq!(
            Cidr::parse("198.18.0.1/15")
                .unwrap()
                .netmask_v4()
                .unwrap()
                .to_string(),
            "255.254.0.0"
        );
        assert_eq!(
            Cidr::parse("198.18.0.1/24")
                .unwrap()
                .netmask_v4()
                .unwrap()
                .to_string(),
            "255.255.255.0"
        );
    }

    #[test]
    fn interface_name_whitelist() {
        assert!(validate_interface_name("utun4").is_ok());
        assert!(validate_interface_name("en0").is_ok());
        assert!(validate_interface_name("lo0").is_ok());
        assert!(validate_interface_name("").is_err());
        assert!(validate_interface_name("-rf").is_err());
        assert!(validate_interface_name("utun0; rm").is_err());
        assert!(validate_interface_name("utun0/../../x").is_err());
    }

    #[test]
    fn service_name_allows_wifi_but_not_control_chars() {
        assert!(validate_service_name("Wi-Fi").is_ok());
        assert!(validate_service_name("USB 10/100/1000 LAN").is_ok());
        assert!(validate_service_name("Wi-Fi\n").is_err());
        assert!(validate_service_name("").is_err());
    }

    #[test]
    fn parse_cidrs_parses_a_batch_and_rejects_any_bad_entry() {
        let items = vec!["198.18.0.1/15".to_string(), "0.0.0.0/1".to_string()];
        let parsed = parse_cidrs(&items).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].prefix, 15);

        let bad = vec!["198.18.0.1/15".to_string(), "not-an-ip/24".to_string()];
        assert!(parse_cidrs(&bad).is_err());
    }
}
