//! One authenticated Hasheous lookup, to prove the person's own key is used.
//!
//! Sends only the SHA-1 of a 64-byte synthetic buffer (no file, no path).
//! Prints labels only: whether a key was loaded, and the outcome category.
//! The key's value is never printed or logged.

use std::sync::atomic::AtomicBool;

use archivefs_core::identity_source::hasheous::{
    HasheousClient, HasheousConfig, HasheousHashSet, HasheousLookupOutcome, HasheousRequestError,
    UreqTransport,
};
use archivefs_core::metadata_engine::keys::{ProviderKey, default_hasheous_key_file};
use sha1::{Digest, Sha1};

fn main() {
    let bytes: Vec<u8> = (0u8..64).collect();
    let sha1: String = Sha1::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let path = default_hasheous_key_file();
    let key = match ProviderKey::load("Hasheous", path.as_deref()) {
        Ok(key) => key,
        Err(why) => {
            println!("key: not usable ({why})");
            return;
        }
    };
    println!("key: loaded from the default key file (value not shown)");
    let config = HasheousConfig {
        enabled: true,
        ..HasheousConfig::default()
    };
    let transport = UreqTransport::new(config.timeout);
    let hash_set = HasheousHashSet {
        sha1: Some(sha1),
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);
    let outcome = key.with_value(|value| {
        HasheousClient::new(&config, &transport)
            .with_client_api_key(Some(value))
            .lookup(&hash_set, Some(&cancel))
    });
    match outcome {
        Ok(HasheousLookupOutcome::Found(_)) => println!("authenticated lookup: found"),
        Ok(HasheousLookupOutcome::NoMatch) => {
            println!("authenticated lookup: accepted, no match (a valid result)")
        }
        Err(HasheousRequestError::Authentication { .. }) => {
            println!("authenticated lookup: key refused (authentication)")
        }
        Err(HasheousRequestError::PermissionDenied { .. }) => {
            println!("authenticated lookup: key refused (permission)")
        }
        Err(HasheousRequestError::RateLimited { .. }) => {
            println!("authenticated lookup: rate limited")
        }
        Err(other) => println!("authenticated lookup: failed ({})", other.detail()),
    }
}
