//! On-chain public key registry (MIP-0003).
//!
//! A post-quantum public key is large: 1952 bytes for ML-DSA-65, against 32 bytes for Ed25519.
//! The registry records the key of an account once, in the ledger, so that the later operations
//! of that account carry a 33 byte reference to the key instead of the key.
//!
//! * The key of a user address is recorded in the datastore of that address, under
//!   [`PUBLIC_KEY_REGISTRY_DATASTORE_KEY`], as the bytes of the key (its version, then the key).
//!   The address is the hash of these bytes: an entry holds the key of its address or is
//!   ignored, see [`registered_public_key_from_datastore_value`]. No one else can register a
//!   key for an address.
//! * The key is recorded by the execution of the first operation that the account signs with
//!   the key in full, and the account pays the storage. Once recorded, the entry is never
//!   changed nor deleted.
//! * An operation whose creator public key is a reference to the registry
//!   ([`massa_signature::PublicKey::registry_reference`]) is verified against the registered
//!   key, read from the final state. Only operations can be signed this way: block headers,
//!   endorsements and denunciations always carry the key.

use crate::address::Address;
use massa_signature::PublicKey;

/// Key of the datastore entry of a user address that records the public key of that address
pub const PUBLIC_KEY_REGISTRY_DATASTORE_KEY: &[u8] = b"MASSA_PUBLIC_KEY";

/// Reads the public key registered for `address` from the value of its registry datastore
/// entry.
///
/// Returns `None` if the value is not exactly the bytes of the public key from which the
/// address derives. Such an entry can only have been written before the registry was
/// activated, when its key was an ordinary datastore key, and it registers nothing.
pub fn registered_public_key_from_datastore_value(
    address: &Address,
    value: &[u8],
) -> Option<PublicKey> {
    let public_key = PublicKey::from_bytes(value).ok()?;
    // a reference is not a key, and no bytes may follow the key
    if public_key.is_registry_reference() || public_key.get_ser_len() != value.len() {
        return None;
    }
    (Address::from_public_key(&public_key) == *address).then_some(public_key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use massa_signature::KeyPair;

    #[test]
    fn test_registered_public_key_from_datastore_value() {
        for version in [0u64, 1] {
            let public_key = KeyPair::generate(version).unwrap().get_public_key();
            let address = Address::from_public_key(&public_key);
            let value = public_key.to_bytes();

            // the entry of an address registers the key of that address
            assert_eq!(
                registered_public_key_from_datastore_value(&address, &value),
                Some(public_key.clone())
            );

            // not the key of another address
            let other =
                Address::from_public_key(&KeyPair::generate(version).unwrap().get_public_key());
            assert_eq!(
                registered_public_key_from_datastore_value(&other, &value),
                None
            );

            // not with missing or extra bytes
            assert_eq!(
                registered_public_key_from_datastore_value(&address, &value[..value.len() - 1]),
                None
            );
            let mut longer = value.clone();
            longer.push(0);
            assert_eq!(
                registered_public_key_from_datastore_value(&address, &longer),
                None
            );

            // a reference is not a key, even if it gives the same address
            let reference = public_key.registry_reference();
            assert_eq!(Address::from_public_key(&reference), address);
            assert_eq!(
                registered_public_key_from_datastore_value(&address, &reference.to_bytes()),
                None
            );
        }
        let address = Address::from_public_key(&KeyPair::generate(1).unwrap().get_public_key());
        assert_eq!(
            registered_public_key_from_datastore_value(&address, &[]),
            None
        );
        assert_eq!(
            registered_public_key_from_datastore_value(&address, &[9, 9, 9]),
            None
        );
    }
}
