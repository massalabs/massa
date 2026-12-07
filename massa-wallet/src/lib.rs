// Copyright (c) 2022 MASSA LABS <info@massa.net>
//! Standalone massa wallet
//! Keypair management
#![warn(missing_docs)]
#![warn(unused_crate_dependencies)]

pub use error::WalletError;

use massa_cipher::{decrypt, encrypt, CipherData, Salt};
use massa_hash::Hash;
use massa_models::address::Address;
use massa_models::composite::PubkeySig;
use massa_models::operation::{Operation, OperationSerializer, SecureShareOperation};
use massa_models::prehash::{PreHashMap, PreHashSet};
use massa_models::secure_share::SecureShareContent;
use massa_signature::{KeyPair, PublicKey};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::Entry;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use zeroize::{Zeroize, ZeroizeOnDrop};

mod error;

const WALLET_VERSION: u64 = 1;

/// Contains the keypairs created in the wallet.
#[derive(Clone, Debug, Deserialize, Serialize, Zeroize, ZeroizeOnDrop)]
pub struct Wallet {
    /// Keypairs and addresses
    #[zeroize(skip)]
    pub keys: PreHashMap<Address, KeyPair>,
    /// Path to the file containing the keypairs (encrypted)
    #[zeroize(skip)]
    wallet_path: PathBuf,
    /// Password
    password: String,
    /// chain id
    chain_id: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
/// Follow the standard: https://github.com/massalabs/massa-standards/blob/main/wallet/file-format.md
struct WalletFileFormat {
    version: u64,
    nickname: String,
    address: String,
    salt: Salt,
    nonce: [u8; 12],
    ciphered_data: Vec<u8>,
    public_key: Vec<u8>,
}

//TODO: Use exports and mock it
impl Wallet {
    /// Generates a new wallet initialized with the provided file content
    pub fn new(path: PathBuf, password: String, chain_id: u64) -> Result<Wallet, WalletError> {
        if path.is_dir() {
            let mut keys = PreHashMap::default();
            for entry in std::fs::read_dir(&path)? {
                let entry = entry?;
                let path = entry.path();
                if path.is_file() {
                    const WALLET_EXTENSIONS: [&str; 2] = ["yaml", "yml"];
                    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                        continue;
                    };
                    if !WALLET_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()) {
                        continue;
                    }
                    let content = &std::fs::read(&path)?[..];
                    let mut wallet = serde_yaml::from_slice::<WalletFileFormat>(content)?;
                    if wallet.version == 0 {
                        // fix bug in handling version 0
                        wallet.version = 1;
                    }
                    // check version
                    if wallet.version != WALLET_VERSION {
                        return Err(WalletError::VersionError(format!(
                            "Unsupported wallet version {}",
                            wallet.version
                        )));
                    }
                    let mut secret_key = decrypt(
                        &password,
                        CipherData {
                            salt: wallet.salt,
                            nonce: wallet.nonce,
                            encrypted_bytes: wallet.ciphered_data,
                        },
                    )?;
                    // check secret key length
                    match secret_key.len() {
                        33 => {
                            // standard compliant: version(1B) + privkey(32B)
                        },
                        65 => {
                            // version(1B) + privkey(32B) + pubkey(32B)
                            // truncate to standard compliant: version(1B) + privkey(32B)
                            secret_key.truncate(33);
                        },
                        32 | 64 if wallet.version == 0 => {
                            return Err(WalletError::VersionError("Your wallet is from an old version that does not follow the standard. Please create a new wallet.".to_string()))
                        }
                        _ => {
                            return Err(WalletError::VersionError("Invalid wallet/version matching: your wallet does not follow its version's secret key encoding format.".to_string()))
                        }
                    }
                    let keypair = KeyPair::from_bytes(&secret_key)?;
                    // Do not trust the plaintext metadata: verify that the
                    // decrypted keypair actually derives the declared address.
                    // Otherwise a tampered wallet file could relabel encrypted
                    // key material under a forged address, misbinding local
                    // wallet state and address-based lookups.
                    let declared_address = Address::from_str(&wallet.address)?;
                    let derived_address = Address::from_public_key(&keypair.get_public_key());
                    if derived_address != declared_address {
                        return Err(WalletError::InconsistentWalletFile(format!(
                            "wallet file declares address {} but the decrypted key derives {}",
                            declared_address, derived_address
                        )));
                    }
                    keys.insert(derived_address, keypair);
                }
            }
            Ok(Wallet {
                keys,
                wallet_path: path,
                password,
                chain_id,
            })
        } else {
            let wallet = Wallet {
                keys: PreHashMap::default(),
                wallet_path: path,
                password,
                chain_id,
            };
            wallet.save()?;
            Ok(wallet)
        }
    }

    /// Sign arbitrary message with the associated keypair
    /// returns none if the address isn't in the wallet or if an error occurred during the signature
    /// else returns the public key that signed the message and the signature
    pub fn sign_message(&self, address: &Address, msg: Vec<u8>) -> Option<PubkeySig> {
        if let Some(key) = self.keys.get(address) {
            if let Ok(signature) = key.sign(&Hash::compute_from(&msg)) {
                Some(PubkeySig {
                    public_key: key.get_public_key(),
                    signature,
                })
            } else {
                None
            }
        } else {
            None
        }
    }

    /// Adds a list of keypairs to the wallet, returns their addresses.
    /// The wallet file is updated.
    pub fn add_keypairs(&mut self, keys: Vec<KeyPair>) -> Result<Vec<Address>, WalletError> {
        let mut changed = false;
        let mut addrs = Vec::with_capacity(keys.len());
        for key in keys {
            let addr = Address::from_public_key(&key.get_public_key());
            if let Entry::Vacant(e) = self.keys.entry(addr) {
                e.insert(key);
                changed = true;
            }
            addrs.push(addr);
        }
        if changed {
            self.save()?;
        }
        Ok(addrs)
    }

    /// Removes wallet entries given a list of addresses. Missing entries are ignored.
    /// call save() to persist the changes on disk.
    pub fn remove_addresses(&mut self, addresses: &Vec<Address>) -> Result<bool, WalletError> {
        let mut changed = false;
        for address in addresses {
            if self.keys.remove(address).is_some() {
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Finds the keypair associated with given address
    pub fn find_associated_keypair(&self, address: &Address) -> Option<&KeyPair> {
        self.keys.get(address)
    }

    /// Finds the public key associated with given address
    pub fn find_associated_public_key(&self, address: &Address) -> Option<PublicKey> {
        self.keys
            .get(address)
            .map(|keypair| keypair.get_public_key())
    }

    /// Get all addresses in the wallet
    pub fn get_wallet_address_list(&self) -> PreHashSet<Address> {
        self.keys.keys().copied().collect()
    }

    /// Returns `true` if `path` is a wallet file managed by this module, i.e. a
    /// `wallet_*.yaml` / `wallet_*.yml` file written by [`Wallet::save`].
    ///
    /// The stale-file cleanup in `save` must only ever remove such files so that
    /// unrelated files living in the same directory (backups, exports, recovery
    /// notes, other custody material, subdirectories, ...) are never deleted.
    fn is_managed_wallet_file(path: &Path) -> bool {
        if !path.is_file() {
            return false;
        }
        let ext_ok = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| {
                let e = e.to_ascii_lowercase();
                e == "yaml" || e == "yml"
            })
            .unwrap_or(false);
        let name_ok = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.starts_with("wallet_"))
            .unwrap_or(false);
        ext_ok && name_ok
    }

    /// Save the wallets in a directory, each wallet in a yaml file.
    pub fn save(&self) -> Result<(), WalletError> {
        let mut existing_keys: HashSet<PathBuf> = HashSet::new();
        if !self.wallet_path.exists() {
            std::fs::create_dir_all(&self.wallet_path)?;
        } else {
            let read_dir = std::fs::read_dir(&self.wallet_path)?;
            for path in read_dir {
                let path = path?.path();
                // Only track files we manage, so cleanup can never delete
                // unrelated files that happen to sit in the wallet directory.
                if Self::is_managed_wallet_file(&path) {
                    existing_keys.insert(path);
                }
            }
        }
        let mut persisted_keys: HashSet<PathBuf> = HashSet::new();
        // write the keys in the directory
        for (addr, keypair) in &self.keys {
            let encrypted_secret = encrypt(&self.password, &keypair.to_bytes())?;
            let file_formatted = WalletFileFormat {
                version: WALLET_VERSION,
                nickname: addr.to_string(),
                address: addr.to_string(),
                salt: encrypted_secret.salt,
                nonce: encrypted_secret.nonce,
                ciphered_data: encrypted_secret.encrypted_bytes,
                public_key: keypair.get_public_key().to_bytes().to_vec(),
            };
            let ser_keys = serde_yaml::to_string(&file_formatted)?;
            let file_path = self.wallet_path.join(format!("wallet_{}.yaml", addr));

            std::fs::write(&file_path, ser_keys)?;
            persisted_keys.insert(file_path);
        }

        let to_remove = existing_keys.difference(&persisted_keys);
        for path in to_remove {
            std::fs::remove_file(path)?;
        }

        Ok(())
    }

    /// Export keys and addresses
    pub fn get_full_wallet(&self) -> &PreHashMap<Address, KeyPair> {
        &self.keys
    }

    /// Signs an operation with the keypair corresponding to the given address
    pub fn create_operation(
        &self,
        content: Operation,
        address: Address,
    ) -> Result<SecureShareOperation, WalletError> {
        let sender_keypair = self
            .find_associated_keypair(&address)
            .ok_or(WalletError::MissingKeyError(address))?;
        Ok(Operation::new_verifiable(
            content,
            OperationSerializer::new(),
            sender_keypair,
            self.chain_id,
        )
        .unwrap())
    }

    /// Signs an operation with the keypair corresponding to the given address. The operation
    /// carries a reference to the public key in the on-chain public key registry in place of
    /// the key, which makes it smaller: the network accepts it only once the key of the
    /// address is recorded in the registry and final.
    pub fn create_operation_by_registry_reference(
        &self,
        content: Operation,
        address: Address,
    ) -> Result<SecureShareOperation, WalletError> {
        let sender_keypair = self
            .find_associated_keypair(&address)
            .ok_or(WalletError::MissingKeyError(address))?;
        Ok(content
            .new_verifiable_by_registry_reference(
                OperationSerializer::new(),
                sender_keypair,
                self.chain_id,
            )
            .unwrap())
    }
}

impl std::fmt::Display for Wallet {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        writeln!(f)?;
        for (addr, keypair) in &self.keys {
            writeln!(f, "Secret key: {}", keypair)?;
            writeln!(f, "Public key: {}", keypair.get_public_key())?;
            writeln!(f, "Address: {}", addr)?;
        }
        Ok(())
    }
}

/// Test utils
#[cfg(feature = "test-exports")]
pub mod test_exports;

#[cfg(all(test, feature = "test-exports"))]
mod tests {
    use super::*;
    use massa_signature::KeyPair;
    use tempfile::TempDir;

    #[test]
    fn save_only_removes_managed_wallet_files() {
        let dir = TempDir::new().unwrap();
        let dir_path = dir.path().to_path_buf();

        // Unrelated files that must survive a save().
        let notes = dir_path.join("notes.txt");
        let backup = dir_path.join("backup.yaml"); // yaml, but not a wallet_ file
        let stale = dir_path.join("wallet_stale.yaml"); // managed -> should be removed
        std::fs::write(&notes, b"important recovery notes").unwrap();
        std::fs::write(&backup, b"not: a-wallet").unwrap();
        std::fs::write(&stale, b"stale: wallet").unwrap();

        let wallet = Wallet {
            keys: PreHashMap::default(),
            wallet_path: dir_path.clone(),
            password: "pw".to_string(),
            chain_id: 0,
        };
        wallet.save().unwrap();

        assert!(notes.exists(), "unrelated non-yaml file must be preserved");
        assert!(backup.exists(), "non-wallet .yaml file must be preserved");
        assert!(
            !stale.exists(),
            "stale managed wallet_*.yaml file must be removed"
        );
    }

    #[test]
    fn honest_wallet_loads_and_tampered_address_is_rejected() {
        let dir = TempDir::new().unwrap();
        let dir_path = dir.path().to_path_buf();

        // Create a wallet with a single keypair and persist it.
        let mut wallet = Wallet::new(dir_path.clone(), "pw".to_string(), 0).unwrap();
        let kp = KeyPair::generate(0).unwrap();
        let addr = Address::from_public_key(&kp.get_public_key());
        wallet.add_keypairs(vec![kp]).unwrap();

        // An untampered reload succeeds and binds the right address.
        let reloaded = Wallet::new(dir_path.clone(), "pw".to_string(), 0).unwrap();
        assert!(reloaded.keys.contains_key(&addr));

        // Tamper: relabel the declared address to an unrelated one while leaving
        // the encrypted key material unchanged.
        let file = dir_path.join(format!("wallet_{}.yaml", addr));
        let content = std::fs::read(&file).unwrap();
        let mut parsed: WalletFileFormat = serde_yaml::from_slice(&content).unwrap();
        let other = Address::from_public_key(&KeyPair::generate(0).unwrap().get_public_key());
        parsed.address = other.to_string();
        std::fs::write(&file, serde_yaml::to_string(&parsed).unwrap()).unwrap();

        // Loading the tampered file must be rejected rather than silently
        // binding the key under the forged address.
        let err = Wallet::new(dir_path, "pw".to_string(), 0)
            .expect_err("a tampered declared address must be rejected");
        assert!(matches!(err, WalletError::InconsistentWalletFile(_)));
    }
}
