//! Planned TLS termination and certificate management.
//!
//! Issue certificates for validated names using ACME HTTP-01 or TLS-ALPN-01.
//! Renew before expiry and replace the certificate set without interrupting
//! existing connections. Redirect names also need certificates.
