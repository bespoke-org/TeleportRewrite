use super::{update, Network, Path, Uplink};
use core_foundation::{
    array::CFArray,
    base::{CFType, TCFType},
    boolean::CFBoolean,
    dictionary::CFDictionary,
    propertylist::CFPropertyList,
    runloop::{kCFRunLoopDefaultMode, CFRunLoop, CFRunLoopRunResult},
    string::CFString,
};
use std::collections::BTreeSet;
use std::net::IpAddr;
use std::str::FromStr;
use std::time::Duration;
use system_configuration::dynamic_store::{SCDynamicStoreBuilder, SCDynamicStoreCallBackContext};
use tokio::sync::watch;

const IPV4: &str = "State:/Network/Global/IPv4";
const IPV6: &str = "State:/Network/Global/IPv6";

fn value(dict: &CFDictionary, key: &str) -> Option<CFType> {
    let value = dict.find(CFString::new(key).as_CFTypeRef())?;
    // SAFETY: the dynamic store returns property lists. Retain the value while dict owns it.
    Some(unsafe { CFType::wrap_under_get_rule(*value) })
}

fn string(value: CFType) -> Option<String> {
    Some(value.downcast_into::<CFString>()?.to_string())
}

fn sample(
    read: impl Fn(&str) -> Option<CFPropertyList>,
    ipv6_service: &mut Option<String>,
) -> Option<Uplink> {
    let config = |key: &str| read(key)?.downcast_into::<CFDictionary>();
    let (v4_interface, ipv4) = config(IPV4)
        .and_then(|v| path(&read, v, "PrimaryInterface", "IPv4"))
        .unzip();
    let v6 = if let Some(dict) = config(IPV6) {
        *ipv6_service = value(&dict, "PrimaryService")
            .and_then(string)
            .map(|id| format!("State:/Network/Service/{id}/IPv6"));
        path(&read, dict, "PrimaryInterface", "IPv6")
    } else if ipv4.is_none() {
        // On IPv6-only Wi-Fi, committing the tunnel can remove Global/IPv6.
        // Re-read the last primary service, never reuse a cached router or address.
        let service = config(ipv6_service.as_deref()?)?;
        path(&read, service, "InterfaceName", "IPv6")
    } else {
        *ipv6_service = None;
        None
    };
    let (v6_interface, ipv6) = v6.unzip();
    // Xray binds both families to one interface. Follow the helper's IPv4-first choice.
    let ipv6 = ipv6.filter(|_| v4_interface.is_none() || v4_interface == v6_interface);
    let interface = v4_interface.or(v6_interface)?;
    // DHCP can finish before macOS probes for a login page. Keep using the
    // service's own DNS until Captive Network Assistant finishes on this interface.
    let captive = format!("State:/Network/Interface/{interface}/CaptiveNetwork");
    if config(&captive).is_some_and(sign_in_pending) {
        return None;
    }
    Some(Uplink {
        interface,
        ipv4,
        ipv6,
    })
}

fn sign_in_pending(status: CFDictionary) -> bool {
    if value(&status, "WaitingOnUI")
        .and_then(|v| v.downcast_into::<CFBoolean>())
        .is_some_and(bool::from)
    {
        return true;
    }
    // This schema is undocumented. macOS can keep reporting "Evaluate" on a
    // working network, so only WaitingOnUI above should block that stage.
    matches!(
        value(&status, "Stage").and_then(string).as_deref(),
        Some(
            "Detecting"
                | "Probe"
                | "Probing"
                | "ThirdPartyApp"
                | "Websheet"
                | "WebSheet"
                | "Login"
                | "UIRequired"
                | "CredentialQuery"
                | "Authenticating"
                | "Offline"
        )
    )
}

fn path<A: FromStr + Copy + Ord + Into<IpAddr>>(
    read: &impl Fn(&str) -> Option<CFPropertyList>,
    config: CFDictionary,
    interface_key: &str,
    family: &str,
) -> Option<(String, Path<A>)> {
    let interface = string(value(&config, interface_key)?)?;
    if interface.starts_with("utun") || interface == "lo0" {
        return None;
    }
    let key = format!("State:/Network/Interface/{interface}/{family}");
    let details = read(&key)?.downcast_into::<CFDictionary>()?;
    let addresses = value(&details, "Addresses")?.downcast_into::<CFArray>()?;
    let parse = |raw: CFType| {
        let ip = string(raw)?.split('%').next()?.parse::<A>().ok()?;
        (!ip.into().is_unspecified()).then_some(ip)
    };
    // A link-local address can stay unchanged while the routable IPv6 prefix changes.
    let addresses: BTreeSet<_> = addresses
        .iter()
        .filter_map(|raw| {
            // SAFETY: the array owns its property list elements.
            let ip = parse(unsafe { CFType::wrap_under_get_rule(*raw) })?;
            (!matches!(ip.into(), IpAddr::V6(v6) if v6.is_unicast_link_local())).then_some(ip)
        })
        .collect();
    let router = parse(value(&config, "Router")?)?;
    (!addresses.is_empty()).then_some((interface, Path { router, addresses }))
}

pub(crate) fn observe() -> Network {
    let (tx, rx) = watch::channel(None);
    tokio::task::spawn_blocking(move || {
        // Global/IPv6 may still be absent when the store observer re-registers.
        let mut ipv6_service = None;
        while !tx.is_closed() {
            if let Err(reason) = run(&tx, wake_time(), &mut ipv6_service) {
                tracing::warn!(reason, "Retrying network observation");
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    });
    Network::new(rx)
}

fn wake_time() -> Option<(i64, i32)> {
    let mut time = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut len = std::mem::size_of_val(&time);
    // SAFETY: the kernel may write at most one timeval. No new value is supplied.
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.waketime".as_ptr(),
            std::ptr::from_mut(&mut time).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (result == 0 && len == std::mem::size_of_val(&time)).then_some((time.tv_sec, time.tv_usec))
}

fn run(
    tx: &watch::Sender<Option<Uplink>>,
    mut wake: Option<(i64, i32)>,
    ipv6_service: &mut Option<String>,
) -> Result<(), &'static str> {
    if wake.is_none() {
        tracing::warn!("Could not read the last wake time for tunnel recovery");
    }
    let store = SCDynamicStoreBuilder::new("Teleport")
        .callback_context(SCDynamicStoreCallBackContext {
            info: (),
            callout: |_, _, _| {},
        })
        .build()
        .ok_or("could not open the SystemConfiguration store")?;
    if !store.set_notification_keys(
        &CFArray::from_CFTypes(&[CFString::new(IPV4), CFString::new(IPV6)]),
        &CFArray::from_CFTypes(&[
            CFString::new("State:/Network/Interface/[^/]+/IPv[46]"),
            CFString::new("State:/Network/Service/[^/]+/IPv6"),
            CFString::new("State:/Network/Interface/[^/]+/CaptiveNetwork"),
        ]),
    ) {
        return Err("could not subscribe to network changes");
    }
    let network = store
        .create_run_loop_source()
        .ok_or("could not create the network event source")?;
    let run_loop = CFRunLoop::get_current();
    let mode = unsafe { kCFRunLoopDefaultMode };
    run_loop.add_source(&network, mode);
    let mut current_path = || sample(|key| store.get(key), ipv6_service);
    // Send a fresh snapshot after re-registration, even if the same path returned.
    tx.send_replace(current_path());
    while !tx.is_closed() {
        // Network changes wake us immediately. Check for same-network wake even when
        // SystemConfiguration has nothing to report.
        let result = CFRunLoop::run_in_mode(mode, Duration::from_secs(1), true);
        if matches!(
            result,
            CFRunLoopRunResult::Finished | CFRunLoopRunResult::Stopped
        ) {
            run_loop.remove_source(&network, mode);
            return Err("network event loop stopped");
        }
        let current = wake_time().or(wake);
        if current != wake {
            wake = current;
            tx.send_replace(current_path());
        } else if result == CFRunLoopRunResult::HandledSource {
            update(tx, current_path());
        }
    }
    run_loop.remove_source(&network, mode);
    Ok(())
}

#[tokio::test]
async fn native_observer_reports_a_new_wake_time_and_stops() {
    let (tx, mut rx) = watch::channel(None);
    let task = tokio::task::spawn_blocking(move || run(&tx, Some((-1, 0)), &mut None));
    tokio::time::timeout(Duration::from_secs(5), async {
        rx.changed().await.unwrap();
        rx.changed().await.unwrap();
        drop(rx);
        task.await.unwrap().unwrap();
    })
    .await
    .unwrap();
}

#[cfg(test)]
fn wifi_v4(key: &str) -> Option<CFPropertyList> {
    use core_foundation::propertylist::CFPropertyListSubClass;
    let global = CFDictionary::from_CFType_pairs(&[
        (CFString::new("PrimaryInterface"), CFString::new("en7")),
        (CFString::new("Router"), CFString::new("192.0.2.1")),
    ])
    .into_untyped();
    let details = CFDictionary::from_CFType_pairs(&[(
        CFString::new("Addresses"),
        CFArray::from_CFTypes(&[CFString::new("192.0.2.3")]),
    )])
    .into_untyped();
    match key {
        IPV4 => Some(global.to_CFPropertyList()),
        "State:/Network/Interface/en7/IPv4" => Some(details.to_CFPropertyList()),
        _ => None,
    }
}

#[test]
fn captive_state_alone_can_suspend_and_resume_the_primary_path() {
    use core_foundation::propertylist::CFPropertyListSubClass;
    let observe = |interface: &str, stage: &str, waiting: bool| {
        let status = CFDictionary::from_CFType_pairs(&[
            (CFString::new("Stage"), CFString::new(stage).as_CFType()),
            (
                CFString::new("WaitingOnUI"),
                CFBoolean::from(waiting).as_CFType(),
            ),
        ]);
        let captive = format!("State:/Network/Interface/{interface}/CaptiveNetwork");
        sample(
            |key| {
                if key == captive {
                    Some(status.to_untyped().to_CFPropertyList())
                } else {
                    wifi_v4(key)
                }
            },
            &mut None,
        )
    };
    let online = sample(wifi_v4, &mut None).unwrap();
    for stage in ["Detecting", "Websheet", "Offline"] {
        assert!(observe("en7", stage, false).is_none());
    }
    assert!(observe("en7", "Evaluate", true).is_none());
    assert!(observe("en7", "Evaluate", false).as_ref() == Some(&online));
    assert!(observe("en7", "Online", true).is_none());
    assert!(observe("en7", "Online", false).as_ref() == Some(&online));
    assert!(observe("en7", "Unrecognized", false).as_ref() == Some(&online));
    assert!(observe("en8", "Websheet", true).as_ref() == Some(&online));
}

#[test]
fn observes_single_and_dual_stack_paths() {
    use core_foundation::propertylist::CFPropertyListSubClass;
    let router = CFDictionary::from_CFType_pairs(&[
        (CFString::new("PrimaryInterface"), CFString::new("en7")),
        (CFString::new("Router"), CFString::new("fe80::1%en7")),
    ])
    .into_untyped();
    let with_v6 = |ips: &[&str], include_v4: bool| {
        let addresses = CFDictionary::from_CFType_pairs(&[(
            CFString::new("Addresses"),
            CFArray::from_CFTypes(&ips.iter().map(|s| CFString::new(s)).collect::<Vec<_>>()),
        )])
        .into_untyped();
        sample(
            |key| match key {
                IPV6 => Some(router.to_CFPropertyList()),
                "State:/Network/Interface/en7/IPv6" => Some(addresses.to_CFPropertyList()),
                _ if include_v4 => wifi_v4(key),
                _ => None,
            },
            &mut None,
        )
        .unwrap()
    };
    let v4_only = sample(wifi_v4, &mut None).unwrap();
    let v6_only = with_v6(&["2001:db8::3"], false);
    assert!(v6_only.ipv4.is_none() && v6_only.ipv6.is_some());
    let dual = |ips: &[&str]| with_v6(ips, true);
    let both = dual(&["fe80::2%en7", "fd00::2", "2001:db8:1::3"]);
    assert_eq!(both.interface, "en7");
    assert!(both.ipv4 == v4_only.ipv4);
    assert_eq!(both.routers().ipv4.unwrap().octets(), [192, 0, 2, 1]);
    assert_eq!(both.routers().ipv6.unwrap().to_string(), "fe80::1");
    assert!(dual(&["fe80::2%en7"]) == v4_only);
    assert!(dual(&["2001:db8:1::3", "fd00::2"]) == both);
    assert!(dual(&["fd00::2", "2001:db8:2::3"]) != both);
    assert!(sample(|_| None, &mut None).is_none());
}

#[test]
fn ipv6_only_uplink_survives_loss_of_global_route_but_not_loss_of_service() {
    use core_foundation::propertylist::CFPropertyListSubClass;
    let global = CFDictionary::from_CFType_pairs(&[
        (CFString::new("PrimaryService"), CFString::new("wifi")),
        (CFString::new("PrimaryInterface"), CFString::new("en7")),
        (CFString::new("Router"), CFString::new("fe80::1%en7")),
    ])
    .into_untyped();
    let mut service = None;
    let mut observe = |primary: bool, router: Option<&str>, address: Option<&str>| {
        sample(
            |key| match key {
                IPV6 if primary => Some(global.to_CFPropertyList()),
                "State:/Network/Service/wifi/IPv6" => Some(
                    CFDictionary::from_CFType_pairs(&[
                        (CFString::new("InterfaceName"), CFString::new("en7")),
                        (CFString::new("Router"), CFString::new(router?)),
                    ])
                    .into_untyped()
                    .to_CFPropertyList(),
                ),
                "State:/Network/Interface/en7/IPv6" => Some(
                    CFDictionary::from_CFType_pairs(&[(
                        CFString::new("Addresses"),
                        CFArray::from_CFTypes(&[CFString::new(address?)]),
                    )])
                    .into_untyped()
                    .to_CFPropertyList(),
                ),
                _ => None,
            },
            &mut service,
        )
    };
    let ip = Some("2001:db8::3");
    let router = Some("fe80::1");
    assert!(observe(false, router, ip).is_none());
    let original = observe(true, router, ip).unwrap();
    assert!(observe(false, router, ip).as_ref() == Some(&original));
    assert!(observe(false, Some("fe80::2"), ip).unwrap() != original);
    assert!(observe(false, router, Some("2001:db8::4")).unwrap() != original);
    assert!(observe(false, router, Some("fe80::3")).is_none());
    assert!(observe(false, router, None).is_none());
    assert!(observe(false, None, ip).is_none());
}
