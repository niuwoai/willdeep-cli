# Loopback LAN chat verification

isolated Runtime + loopback HTTPS/WSS wire fixture, no terminal frontend or Android app

- PASS unavailable Daemon stays stopped
- PASS registered workspace only; no terminal frontend
- PASS pinned TLS, ephemeral port, one-time pairing and isolated devices
- PASS desktop-created session: first mobile message, lost ACK, no resend, UTF-8 unchanged
- PASS two mobile-created sessions, no automatic submission or duplicate creation
- PASS independent histories and same selected session after reconnect
- PASS create and session revocation, device disconnect, approvals stay on Mac
- PASS gateway shutdown leaves original Daemon alive
