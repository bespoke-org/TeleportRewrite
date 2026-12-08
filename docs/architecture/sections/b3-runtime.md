# B3 · Runtime and service assembly (daemon / datapath / stats / probe)

## Why run the daemon separately?

A crashed or reloaded UI leaves the tunnel running. CI can exercise business logic through real Xray without a WebView. The CLI can run the same operations headlessly through the shared UI protocol, and a crash can be attributed to its process. This costs one AF_UNIX round trip and a socket lifecycle. This is the only new process boundary justified here. Internal TCP microservices would add no benefit.

## Why avoid sleeps during startup?

A listening port is a readiness signal independent of Xray log formats. Polling adds half a polling interval of average delay and can report a timeout when Xray actually exited. Each new stdout or stderr line triggers one connection attempt to each address still pending. The core is ready when all accept connections. EOF on both streams signals `CoreExitedEarly` immediately, with the real exit code and recent output. The `deadline` only bounds failure.

Required addresses include SOCKS and the StatsService API inbound. Xray listeners can become ready separately. A one-off stats connection after only SOCKS was ready previously hit `Connection refused`, leaving the session permanently “Not sampled” even though measurements were possible (I3).

## Why sample on demand?

Query `StatsService` on `Status`. Requests within 100 ms reuse the last sample. Every periodic query generates API traffic. An idle machine could accumulate dozens of bytes even with nobody watching. A timer racing a restart could then display counters reset to zero as a drop in traffic. A failed sample produces `stats: None` (“Not sampled”). A measured zero is a valid sample. On stop, clear the sample and API address because the next session owns its own listener.

## Why restart to switch nodes?

Stop the old core, then start the new one through the same path as the first connection. Hot updates would require version-specific proto/gRPC handling. A node typically switches on a timescale of minutes, while cold start takes hundreds of milliseconds. Overlapping old and new configurations also makes it easy to fall back silently to the old node if the new one fails, violating I2. `SwitchNode` and `Connect` both use the selected node and report the actual `last_error` on failure.
