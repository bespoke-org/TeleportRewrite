# B2 · Configuration and catalog (tp-settings / tp-subs / tp-xrayconf / tp-nodes / tp-cli)

## Why store settings in one JSON file?

There are three fields: `socks_listen`, `selected_node` and `log_level`. A database would add schema migrations and make failures harder to inspect. The file addresses two concerns:

* **Atomic replacement.** Write a sibling `*.tmp` file, then `rename` on the same filesystem. Readers see complete old or new JSON.
* **Visible errors.** Only a missing file selects first-run defaults. Permission errors, invalid UTF-8, invalid JSON and wrong field types return a specific `ErrorBody`. A silent reset would lose settings and display state the user never selected, violating I3. Test: `corrupt_file_is_reported_and_never_reset_to_defaults`.

Store node selection with the other settings so they cannot disagree.

## Why use a stable, readable NodeId?

`NodeId = base64url(protocol|host|port|name)` without padding. The first 16 bytes of a SHA-256 hash would also be stable but would require a database lookup to identify `9f2a…`. A base64 ID decodes to a label such as `vless|a.example.com|443|Tokyo 01`. This makes the ID easy to inspect during troubleshooting. Its construction guarantees:

* **Stability.** Its inputs exclude ordering, subscription source and time. The same server has the same ID across refreshes and formats. An IPv6 fixture checks share links against Clash YAML.
* **No credentials.** UUIDs, passwords and subscription tokens stay out of IDs, logs and tags.
* **Canonical hostnames.** `A.Example.com` and `a.example.com` have the same ID.

The tag `node-<id>` lets stats, routing and saved selection refer to the same node. If the ID disappears on refresh, return `NotFound`. Do not select another node automatically.

## Why generate configuration with a pure function?

`tp_xrayconf::generate(&ConfigInputs) -> Result<String, ErrorBody>` uses no files, processes or clock. Identical inputs give identical output.

1. The mapping from SOCKS to `node-<id>` and the one-to-one relationship between outbound tags and NodeIds can be tested without a running core.
2. Run the generated config through the real `xray run -test -c` to verify the format is accepted.
3. Switching nodes regenerates the entire configuration and restarts the core. Hot updates would introduce a window when disk configuration and the running process disagree. `ConfigInputs` contains no runtime state.

The daemon sets `api_listen` to the SOCKS port plus one. The generator validates this relationship and requires both listeners on loopback. Independently configured ports could leave the core unreachable, while a LAN listener would expose unauthenticated statistics.
