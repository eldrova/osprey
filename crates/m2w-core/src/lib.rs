//! Shared Mac2Windows core: protocol, TLS, pairing, paths, sender, receiver and session.
//!
//! Platform-neutral and free of async runtimes, so it can be tested on macOS.

pub mod base64;
pub mod discovery;
pub mod engine;
pub mod identity;
pub mod input;
pub mod pairing;
pub mod paths;
pub mod png;
pub mod receive;
pub mod send;
pub mod session;
pub mod store;
pub mod transport;
mod volume;
pub mod wire;

#[cfg(test)]
mod tests {
    #[test]
    fn placeholder_passes() {
        assert_eq!(2 + 2, 4);
    }
}
