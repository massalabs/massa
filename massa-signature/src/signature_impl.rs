// Copyright (c) 2022 MASSA LABS <info@massa.net>

use crate::error::MassaSignatureError;

use aws_lc_rs::signature::{
    KeyPair as _, PqdsaKeyPair, UnparsedPublicKey, ML_DSA_65, ML_DSA_65_SIGNING,
};
use ed25519_dalek::{Signer, Verifier};

use massa_hash::{Hash, HASH_SIZE_BYTES};
use massa_serialization::{
    DeserializeError, Deserializer, Serializer, U64VarIntDeserializer, U64VarIntSerializer,
};
use nom::{
    error::{ContextError, ParseError},
    IResult,
};
use rand::{rngs::OsRng, RngCore};
use serde::{
    de::{MapAccess, SeqAccess, Visitor},
    ser::SerializeStruct,
    Deserialize,
};
use std::str::FromStr;
use std::{borrow::Cow, cmp::Ordering, hash::Hasher, ops::Bound::Included, sync::Arc};
use transition::Versioned;
use zeroize::Zeroize;

/// Size in bytes of the seed an ML-DSA-65 key pair is derived from (FIPS 204 `xi`)
const MLDSA_SEED_SIZE_BYTES: usize = 32;
/// Size in bytes of an ML-DSA-65 public key (FIPS 204)
const MLDSA_PUBLIC_KEY_SIZE_BYTES: usize = 1952;
/// Size in bytes of an ML-DSA-65 signature (FIPS 204)
const MLDSA_SIGNATURE_SIZE_BYTES: usize = 3309;

/// ML-DSA-65 key pair: the seed it is derived from, which is its serialized form,
/// and the key pair expanded from that seed.
#[derive(Clone)]
struct MlDsaKeyPair {
    seed: [u8; MLDSA_SEED_SIZE_BYTES],
    key: PqdsaKeyPair,
}

impl MlDsaKeyPair {
    fn from_seed(seed: [u8; MLDSA_SEED_SIZE_BYTES]) -> Result<Self, MassaSignatureError> {
        let key = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, &seed).map_err(|err| {
            MassaSignatureError::ParsingError(format!("invalid ML-DSA seed: {}", err))
        })?;
        Ok(Self { seed, key })
    }
}

impl Drop for MlDsaKeyPair {
    fn drop(&mut self) {
        self.seed.zeroize();
    }
}

/// Bytes of an ML-DSA-65 public key. Shared and on the heap, so that a `PublicKey`
/// of any version stays small and cheap to clone.
type MlDsaPublicKeyBytes = Arc<[u8; MLDSA_PUBLIC_KEY_SIZE_BYTES]>;

/// Bytes of an ML-DSA-65 signature. Shared and on the heap, so that a `Signature`
/// of any version stays small and cheap to clone.
#[derive(Clone, PartialEq, Eq)]
struct MlDsaSignatureBytes(Arc<[u8; MLDSA_SIGNATURE_SIZE_BYTES]>);

impl std::fmt::Debug for MlDsaSignatureBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        // the bytes are not printed: they would take several kilobytes per signature
        write!(f, "MlDsaSignatureBytes({} bytes)", self.0.len())
    }
}

#[allow(missing_docs)]
/// versioned KeyPair used for signature and decryption
///
/// * version 0: Ed25519
/// * version 1: ML-DSA-65 (FIPS 204), post-quantum
#[transition::versioned(versions("0", "1"))]
#[derive(Clone)]
pub struct KeyPair {
    #[transition::field(versions("0"))]
    ed25519: ed25519_dalek::SigningKey,
    #[transition::field(versions("1"))]
    mldsa: MlDsaKeyPair,
}

impl std::fmt::Display for KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            KeyPair::KeyPairV0(keypair) => keypair.fmt(f),
            KeyPair::KeyPairV1(keypair) => keypair.fmt(f),
        }
    }
}

impl std::fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self)
    }
}

const SECRET_PREFIX: char = 'S';

impl FromStr for KeyPair {
    type Err = MassaSignatureError;

    /// # Example
    /// ```
    /// # use massa_signature::KeyPair;
    /// # use std::str::FromStr;
    ///
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let string = keypair.to_string();
    /// let keypair2 = KeyPair::from_str(&string).unwrap();
    /// assert_eq!(keypair.to_string(), keypair2.to_string());
    /// ```
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut chars = s.chars();
        match chars.next() {
            Some(prefix) if prefix == SECRET_PREFIX => {
                let data = chars.collect::<String>();
                let decoded_bs58_check =
                    bs58::decode(data)
                        .with_check(None)
                        .into_vec()
                        .map_err(|_| {
                            MassaSignatureError::ParsingError(format!("bad secret key bs58: {}", s))
                        })?;
                KeyPair::from_bytes(&decoded_bs58_check)
            }
            _ => Err(MassaSignatureError::ParsingError(format!(
                "bad secret prefix for: {}",
                s
            ))),
        }
    }
}

impl KeyPair {
    /// Get the version of the given KeyPair
    pub fn get_version(&self) -> u64 {
        match self {
            KeyPair::KeyPairV0(keypair) => keypair.get_version(),
            KeyPair::KeyPairV1(keypair) => keypair.get_version(),
        }
    }

    /// Generates a new KeyPair of the version given as parameter.
    /// Errors if the version number does not exist
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::KeyPair;
    /// # use massa_hash::Hash;
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    ///
    /// let serialized: String = signature.to_bs58_check();
    pub fn generate(version: u64) -> Result<Self, MassaSignatureError> {
        match version {
            <KeyPair!["0"]>::VERSION => Ok(KeyPairVariant!["0"](<KeyPair!["0"]>::generate())),
            <KeyPair!["1"]>::VERSION => Ok(KeyPairVariant!["1"](<KeyPair!["1"]>::generate())),
            _ => Err(MassaSignatureError::InvalidVersionError(format!(
                "KeyPair version {} doesn't exist.",
                version
            ))),
        }
    }

    /// Returns the Signature produced by signing
    /// data bytes with a `KeyPair`.
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::KeyPair;
    /// # use massa_hash::Hash;
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    /// ```
    pub fn sign(&self, hash: &Hash) -> Result<Signature, MassaSignatureError> {
        match self {
            KeyPair::KeyPairV0(keypair) => keypair.sign(hash).map(Signature::SignatureV0),
            KeyPair::KeyPairV1(keypair) => keypair.sign(hash).map(Signature::SignatureV1),
        }
    }

    /// Return the total length after serialization
    pub fn get_ser_len(&self) -> usize {
        match self {
            KeyPair::KeyPairV0(keypair) => keypair.get_ser_len(),
            KeyPair::KeyPairV1(keypair) => keypair.get_ser_len(),
        }
    }

    /// Return the bytes (as a Vec) representing the keypair
    ///
    /// # Example
    /// ```
    /// # use massa_signature::KeyPair;
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let bytes = keypair.to_bytes();
    /// ```
    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            KeyPair::KeyPairV0(keypair) => keypair.to_bytes(),
            KeyPair::KeyPairV1(keypair) => keypair.to_bytes(),
        }
    }

    /// Get the public key of the keypair
    ///
    /// # Example
    /// ```
    /// # use massa_signature::KeyPair;
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let public_key = keypair.get_public_key();
    /// ```
    pub fn get_public_key(&self) -> PublicKey {
        match self {
            KeyPair::KeyPairV0(keypair) => PublicKey::PublicKeyV0(keypair.get_public_key()),
            KeyPair::KeyPairV1(keypair) => PublicKey::PublicKeyV1(keypair.get_public_key()),
        }
    }

    /// Convert a byte slice to a `KeyPair`
    ///
    /// # Example
    /// ```
    /// # use massa_signature::KeyPair;
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let bytes = keypair.to_bytes();
    /// let keypair2 = KeyPair::from_bytes(&bytes).unwrap();
    /// assert_eq!(keypair.to_string(), keypair2.to_string());
    /// ```
    pub fn from_bytes(data: &[u8]) -> Result<Self, MassaSignatureError> {
        let u64_deserializer = U64VarIntDeserializer::new(Included(0), Included(u64::MAX));
        let (rest, version) = u64_deserializer
            .deserialize::<DeserializeError>(data)
            .map_err(|err| MassaSignatureError::ParsingError(err.to_string()))?;
        match version {
            <KeyPair!["0"]>::VERSION => {
                Ok(KeyPairVariant!["0"](<KeyPair!["0"]>::from_bytes(rest)?))
            }
            <KeyPair!["1"]>::VERSION => {
                Ok(KeyPairVariant!["1"](<KeyPair!["1"]>::from_bytes(rest)?))
            }
            _ => Err(MassaSignatureError::InvalidVersionError(format!(
                "Unknown keypair version: {}",
                version
            ))),
        }
    }
}

#[transition::impl_version(versions("0", "1"))]
impl std::fmt::Display for KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "{}{}",
            SECRET_PREFIX,
            bs58::encode(self.to_bytes()).with_check().into_string()
        )
    }
}

#[transition::impl_version(versions("0"), structures("KeyPair"))]
impl KeyPair {
    pub const SECRET_KEY_BYTES_SIZE: usize = ed25519_dalek::SECRET_KEY_LENGTH;

    /// Return the current version keypair
    pub fn get_version(&self) -> u64 {
        Self::VERSION
    }

    /// Return the total length after serialization
    pub fn get_ser_len(&self) -> usize {
        Self::VERSION_VARINT_SIZE_BYTES + Self::SECRET_KEY_BYTES_SIZE
    }

    /// Return the bytes representing the keypair (should be a reference in the future)
    ///
    /// # Example
    /// ```
    /// # use massa_signature::KeyPair;
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let bytes = keypair.to_bytes();
    /// ```
    pub fn to_bytes(&self) -> Vec<u8> {
        let version_serializer = U64VarIntSerializer::new();
        let mut bytes: Vec<u8> =
            Vec::with_capacity(Self::VERSION_VARINT_SIZE_BYTES + Self::SECRET_KEY_BYTES_SIZE);
        version_serializer
            .serialize(&Self::VERSION, &mut bytes)
            .unwrap();
        bytes.extend_from_slice(&self.ed25519.to_bytes());
        bytes
    }
}

#[transition::impl_version(versions("1"), structures("KeyPair"))]
impl KeyPair {
    /// Size of the serialized secret: the seed the ML-DSA-65 key pair is derived from
    pub const SECRET_KEY_BYTES_SIZE: usize = MLDSA_SEED_SIZE_BYTES;

    /// Return the current version keypair
    pub fn get_version(&self) -> u64 {
        Self::VERSION
    }

    /// Return the total length after serialization
    pub fn get_ser_len(&self) -> usize {
        Self::VERSION_VARINT_SIZE_BYTES + Self::SECRET_KEY_BYTES_SIZE
    }

    /// Return the bytes representing the keypair: the version, then the seed
    pub fn to_bytes(&self) -> Vec<u8> {
        let version_serializer = U64VarIntSerializer::new();
        let mut bytes: Vec<u8> =
            Vec::with_capacity(Self::VERSION_VARINT_SIZE_BYTES + Self::SECRET_KEY_BYTES_SIZE);
        version_serializer
            .serialize(&Self::VERSION, &mut bytes)
            .unwrap();
        bytes.extend_from_slice(&self.mldsa.seed);
        bytes
    }
}

#[transition::impl_version(versions("1"), structures("KeyPair", "Signature", "PublicKey"))]
impl KeyPair {
    /// Returns the ML-DSA-65 signature (FIPS 204, empty context) of the hash bytes.
    pub fn sign(&self, hash: &Hash) -> Result<Signature, MassaSignatureError> {
        let mut signature = [0u8; MLDSA_SIGNATURE_SIZE_BYTES];
        let len = self
            .mldsa
            .key
            .sign(hash.to_bytes().as_slice(), &mut signature)
            .map_err(|_| {
                MassaSignatureError::SignatureError("ML-DSA signing failed".to_string())
            })?;
        if len != MLDSA_SIGNATURE_SIZE_BYTES {
            return Err(MassaSignatureError::SignatureError(format!(
                "ML-DSA signature of unexpected size: {}",
                len
            )));
        }
        Ok(Signature {
            mldsa: MlDsaSignatureBytes(Arc::new(signature)),
        })
    }

    /// Get the public key of the keypair
    pub fn get_public_key(&self) -> PublicKey {
        let bytes: [u8; MLDSA_PUBLIC_KEY_SIZE_BYTES] = self
            .mldsa
            .key
            .public_key()
            .as_ref()
            .try_into()
            .expect("an ML-DSA-65 public key is 1952 bytes long");
        PublicKey {
            mldsa: Arc::new(bytes),
        }
    }

    /// Generate a new `KeyPair`
    pub fn generate() -> Self {
        let mut seed = [0u8; MLDSA_SEED_SIZE_BYTES];
        OsRng.fill_bytes(&mut seed);
        KeyPair {
            mldsa: MlDsaKeyPair::from_seed(seed)
                .expect("any 32-byte seed gives an ML-DSA-65 key pair"),
        }
    }

    /// Convert a byte array of size `SECRET_KEY_BYTES_SIZE` (the seed) to a `KeyPair`.
    ///
    /// IMPORTANT: providing more bytes than needed does not result in an error.
    pub fn from_bytes(data: &[u8]) -> Result<Self, MassaSignatureError> {
        if data.len() < Self::SECRET_KEY_BYTES_SIZE {
            return Err(MassaSignatureError::ParsingError(
                "keypair byte array is of invalid size".to_string(),
            ));
        }
        Ok(KeyPair {
            mldsa: MlDsaKeyPair::from_seed(
                data[..Self::SECRET_KEY_BYTES_SIZE].try_into().unwrap(),
            )?,
        })
    }
}

#[transition::impl_version(versions("0"), structures("KeyPair", "Signature", "PublicKey"))]
impl KeyPair {
    /// Returns the Signature produced by signing
    /// data bytes with a `KeyPair`.
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::KeyPair;
    /// # use massa_hash::Hash;
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    /// ```
    pub fn sign(&self, hash: &Hash) -> Result<Signature, MassaSignatureError> {
        Ok(Signature {
            ed25519: self.ed25519.sign(hash.to_bytes()),
        })
    }

    /// Get the public key of the keypair
    ///
    /// # Example
    /// ```
    /// # use massa_signature::KeyPair;
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let public_key = keypair.get_public_key();
    /// ```
    pub fn get_public_key(&self) -> PublicKey {
        PublicKey {
            ed25519: self.ed25519.verifying_key(),
        }
    }

    /// Generate a new `KeyPair`
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::KeyPair;
    /// # use massa_hash::Hash;
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    ///
    /// let serialized: String = signature.to_bs58_check();
    /// ```
    pub fn generate() -> Self {
        let mut rng = OsRng;
        KeyPair {
            ed25519: ed25519_dalek::SigningKey::generate(&mut rng),
        }
    }

    /// Convert a byte array of size `SECRET_KEY_BYTES_SIZE` to a `KeyPair`.
    ///
    /// IMPORTANT: providing more bytes than needed does not result in an error.
    ///
    /// # Example
    /// ```
    /// # use massa_signature::KeyPair;
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let bytes = keypair.to_bytes();
    /// let keypair2 = KeyPair::from_bytes(&bytes).unwrap();
    /// ```
    pub fn from_bytes(data: &[u8]) -> Result<Self, MassaSignatureError> {
        if data.len() < Self::SECRET_KEY_BYTES_SIZE {
            return Err(MassaSignatureError::ParsingError(
                "keypair byte array is of invalid size".to_string(),
            ));
        }

        Ok(KeyPair {
            ed25519: ed25519_dalek::SigningKey::from_bytes(
                &data[..Self::SECRET_KEY_BYTES_SIZE].try_into().unwrap(),
            ),
        })
    }
}

impl ::serde::Serialize for KeyPair {
    /// `::serde::Serialize` trait for `KeyPair`
    /// if the serializer is human readable,
    /// serialization is done using `serialize_bs58_check`
    /// else, it uses `serialize_binary`
    ///
    /// # Example
    ///
    /// Human readable serialization :
    /// ```
    /// # use massa_signature::KeyPair;
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let serialized: String = serde_json::to_string(&keypair).unwrap();
    /// ```
    ///
    fn serialize<S: ::serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut keypair_serializer = s.serialize_struct("keypair", 2)?;
        keypair_serializer.serialize_field("secret_key", &Cow::from(self.to_string()))?;
        keypair_serializer
            .serialize_field("public_key", &Cow::from(self.get_public_key().to_string()))?;
        keypair_serializer.end()
    }
}

impl<'de> ::serde::Deserialize<'de> for KeyPair {
    /// `::serde::Deserialize` trait for `KeyPair`
    /// if the deserializer is human readable,
    /// deserialization is done using `deserialize_bs58_check`
    /// else, it uses `deserialize_binary`
    ///
    /// # Example
    ///
    /// Human readable deserialization :
    /// ```
    /// # use massa_signature::KeyPair;
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let serialized = serde_json::to_string(&keypair).unwrap();
    /// let deserialized: KeyPair = serde_json::from_str(&serialized).unwrap();
    /// ```
    ///
    fn deserialize<D: ::serde::Deserializer<'de>>(d: D) -> Result<KeyPair, D::Error> {
        enum Field {
            SecretKey,
            PublicKey,
        }

        impl<'de> Deserialize<'de> for Field {
            fn deserialize<D>(deserializer: D) -> Result<Field, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct FieldVisitor;

                impl<'de> Visitor<'de> for FieldVisitor {
                    type Value = Field;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                        formatter.write_str("`secret_key` or `public_key`")
                    }

                    fn visit_str<E>(self, value: &str) -> Result<Field, E>
                    where
                        E: serde::de::Error,
                    {
                        match value {
                            "secret_key" => Ok(Field::SecretKey),
                            "public_key" => Ok(Field::PublicKey),
                            _ => Err(serde::de::Error::unknown_field(value, FIELDS)),
                        }
                    }
                }

                deserializer.deserialize_identifier(FieldVisitor)
            }
        }

        struct KeyPairVisitor;

        impl<'de> Visitor<'de> for KeyPairVisitor {
            type Value = KeyPair;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("{'secret_key': 'xxx', 'public_key': 'xxx'}")
            }

            fn visit_seq<V>(self, mut seq: V) -> Result<KeyPair, V::Error>
            where
                V: SeqAccess<'de>,
            {
                let secret: Cow<str> = seq
                    .next_element()?
                    .ok_or_else(|| serde::de::Error::invalid_length(0, &self))?;
                let _: Cow<str> = seq
                    .next_element()?
                    .ok_or_else(|| serde::de::Error::invalid_length(1, &self))?;
                KeyPair::from_str(&secret).map_err(serde::de::Error::custom)
            }

            fn visit_map<V>(self, mut map: V) -> Result<KeyPair, V::Error>
            where
                V: MapAccess<'de>,
            {
                let mut secret = None;
                let mut public = None;
                while let Some(key) = map.next_key()? {
                    match key {
                        Field::SecretKey => {
                            if secret.is_some() {
                                return Err(serde::de::Error::duplicate_field("secret"));
                            }
                            secret = Some(map.next_value()?);
                        }
                        Field::PublicKey => {
                            if public.is_some() {
                                return Err(serde::de::Error::duplicate_field("public"));
                            }
                            public = Some(map.next_value()?);
                        }
                    }
                }
                let secret: Cow<str> =
                    secret.ok_or_else(|| serde::de::Error::missing_field("secret"))?;
                let _: Cow<str> =
                    public.ok_or_else(|| serde::de::Error::missing_field("public"))?;
                KeyPair::from_str(&secret).map_err(serde::de::Error::custom)
            }
        }

        const FIELDS: &[&str] = &["secret_key", "public_key"];
        d.deserialize_struct("KeyPair", FIELDS, KeyPairVisitor)
    }
}

#[allow(missing_docs)]
/// Public key used to check if a message was encoded
/// by the corresponding `PublicKey`.
/// Generated from the `KeyPair` using `SignatureEngine`
///
/// * version 0: Ed25519
/// * version 1: ML-DSA-65 (FIPS 204), post-quantum
/// * version 127 ([`PUBLIC_KEY_REGISTRY_REFERENCE_VERSION`]): not a key but a reference to a
///   key recorded in the on-chain public key registry, given by the hash of the bytes of that
///   key. It stands for the key where the key itself would be too large to repeat, and
///   signatures cannot be verified against it: the registered key has to be read first.
#[transition::versioned(versions("0", "1", "127"))]
#[derive(Clone, PartialEq, Eq)]
pub struct PublicKey {
    #[transition::field(versions("0"))]
    ed25519: ed25519_dalek::VerifyingKey,
    #[transition::field(versions("1"))]
    mldsa: MlDsaPublicKeyBytes,
    #[transition::field(versions("127"))]
    registered: Hash,
}

/// Version of a `PublicKey` that is a reference to a key of the on-chain public key registry.
///
/// Key pair versions count up from 0. The reference is not a key pair version: it takes the
/// highest version that still serializes on one byte, to stay clear of them.
pub const PUBLIC_KEY_REGISTRY_REFERENCE_VERSION: u64 = 127;

/// A version 0 (Ed25519) public key is 32 bytes and can be copied. `PublicKey`, which can be
/// of any version, cannot: the keys of the later versions are large and kept on the heap.
impl Copy for PublicKeyV0 {}

#[allow(clippy::derived_hash_with_manual_eq)]
impl std::hash::Hash for PublicKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            PublicKey::PublicKeyV0(pubkey) => pubkey.hash(state),
            PublicKey::PublicKeyV1(pubkey) => pubkey.hash(state),
            PublicKey::PublicKeyV127(pubkey) => pubkey.hash(state),
        }
    }
}

impl PartialOrd for PublicKey {
    fn partial_cmp(&self, other: &PublicKey) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PublicKey {
    fn cmp(&self, other: &PublicKey) -> Ordering {
        self.to_bytes().cmp(&other.to_bytes())
    }
}

#[test]
#[ignore]
fn pubkey_ordering() {
    // Note: keep the test code so when implementing PublicKeyV1 if will be easily re activated

    use std::collections::BTreeSet;

    let v0 = vec![
        PublicKey::from_str("P1wiuz54kR2kmvumCELcgxv1YVStCnPK8QQ6os2FNbGYwp188im").unwrap(),
        PublicKey::from_str("P12hzfgN14TCvAM3QgWvpPdHTKLUdqh2NzWqxkr2LAEG5hJmExr1").unwrap(),
    ];
    // let v1 = vec![
    //    PublicKey::from_str("P33GgHz13gmyTPfd1ntSWEr8WyQE6CoYj76EqwesX9VaRQDSc2d").unwrap(),
    //    PublicKey::from_str("P4PSBj9N2trF4Dp3hvQ4CUojAH5HkRMkEFH9BXHAswRvwXsTaGN").unwrap(),
    //];

    let mut map = BTreeSet::new();
    // map.extend(v1);
    map.extend(v0);
    // assert_eq!(map.first(), v0.first())
}

impl std::fmt::Display for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            PublicKey::PublicKeyV0(pubkey) => pubkey.fmt(f),
            PublicKey::PublicKeyV1(pubkey) => pubkey.fmt(f),
            PublicKey::PublicKeyV127(pubkey) => pubkey.fmt(f),
        }
    }
}

impl std::fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self)
    }
}

const PUBLIC_PREFIX: char = 'P';

impl FromStr for PublicKey {
    type Err = MassaSignatureError;

    /// # Example
    /// ```
    /// # use massa_signature::{KeyPair, PublicKey};
    /// # use std::str::FromStr;
    ///
    /// let pubkey = KeyPair::generate(0).unwrap().get_public_key();
    /// let string = pubkey.to_string();
    /// let pubkey_2 = PublicKey::from_str(&string).unwrap();
    /// assert_eq!(pubkey.to_string(), pubkey_2.to_string());
    /// ```
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let mut chars = s.chars();
        match chars.next() {
            Some(prefix) if prefix == PUBLIC_PREFIX => {
                let data = chars.collect::<String>();
                let decoded_bs58_check =
                    bs58::decode(data)
                        .with_check(None)
                        .into_vec()
                        .map_err(|_| {
                            MassaSignatureError::ParsingError("Bad public key bs58".to_owned())
                        })?;
                PublicKey::from_bytes(&decoded_bs58_check)
            }
            _ => Err(MassaSignatureError::ParsingError(
                "Bad public key prefix".to_owned(),
            )),
        }
    }
}

impl PublicKey {
    /// Get the version of the given PublicKey
    pub fn get_version(&self) -> u64 {
        match self {
            PublicKey::PublicKeyV0(_) => <PublicKey!["0"]>::VERSION,
            PublicKey::PublicKeyV1(_) => <PublicKey!["1"]>::VERSION,
            PublicKey::PublicKeyV127(_) => <PublicKey!["127"]>::VERSION,
        }
    }

    /// Reference to this public key in the on-chain public key registry: the hash of its bytes.
    ///
    /// The reference says nothing on whether the key is registered. The reference of a
    /// reference is itself.
    ///
    /// # Example
    /// ```
    /// # use massa_signature::KeyPair;
    /// let public_key = KeyPair::generate(1).unwrap().get_public_key();
    /// let reference = public_key.registry_reference();
    /// assert!(reference.is_registry_reference());
    /// assert!(reference.is_registry_reference_to(&public_key));
    /// assert!(reference.to_bytes().len() < public_key.to_bytes().len());
    /// ```
    pub fn registry_reference(&self) -> PublicKey {
        match self {
            PublicKey::PublicKeyV127(_) => self.clone(),
            _ => PublicKey::PublicKeyV127(PublicKeyV127 {
                registered: Hash::compute_from(&self.to_bytes()),
            }),
        }
    }

    /// Whether this is a reference to a key of the on-chain public key registry, not a key
    pub fn is_registry_reference(&self) -> bool {
        matches!(self, PublicKey::PublicKeyV127(_))
    }

    /// If this is a reference to a key of the on-chain public key registry, the hash of the
    /// bytes of the key it refers to
    pub fn registry_reference_hash(&self) -> Option<Hash> {
        match self {
            PublicKey::PublicKeyV127(reference) => Some(reference.registered),
            _ => None,
        }
    }

    /// Whether this is a registry reference to `public_key`, which must be a key and not
    /// itself a reference
    pub fn is_registry_reference_to(&self, public_key: &PublicKey) -> bool {
        match self {
            PublicKey::PublicKeyV127(reference) => {
                !public_key.is_registry_reference()
                    && reference.registered == Hash::compute_from(&public_key.to_bytes())
            }
            _ => false,
        }
    }

    /// Checks if the `Signature` associated with data bytes
    /// was produced with the `KeyPair` associated to given `PublicKey`.
    ///
    /// A reference to the public key registry verifies nothing: the caller has to read the
    /// registered key and verify against that key.
    pub fn verify_signature(
        &self,
        hash: &Hash,
        signature: &Signature,
    ) -> Result<(), MassaSignatureError> {
        match (self, signature) {
            (PublicKey::PublicKeyV0(pubkey), Signature::SignatureV0(signature)) => {
                pubkey.verify_signature(hash, signature)
            }
            (PublicKey::PublicKeyV1(pubkey), Signature::SignatureV1(signature)) => {
                pubkey.verify_signature(hash, signature)
            }
            (PublicKey::PublicKeyV127(_), _) => Err(MassaSignatureError::SignatureError(
                "Signature verification failed: the public key is a reference to the public key registry, the registered key is needed".to_string(),
            )),
            _ => Err(MassaSignatureError::SignatureError(
                "Signature verification failed: the public key and the signature are of different versions".to_string(),
            )),
        }
    }

    /// Serialize a `PublicKey` as bytes.
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::{PublicKey, KeyPair};
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    ///
    /// let serialize = keypair.get_public_key().to_bytes();
    /// ```
    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            PublicKey::PublicKeyV0(pubkey) => pubkey.to_bytes(),
            PublicKey::PublicKeyV1(pubkey) => pubkey.to_bytes(),
            PublicKey::PublicKeyV127(pubkey) => pubkey.to_bytes(),
        }
    }

    /// Return the total length after serialization
    pub fn get_ser_len(&self) -> usize {
        match self {
            PublicKey::PublicKeyV0(pubkey) => pubkey.get_ser_len(),
            PublicKey::PublicKeyV1(pubkey) => pubkey.get_ser_len(),
            PublicKey::PublicKeyV127(pubkey) => pubkey.get_ser_len(),
        }
    }

    /// Deserialize a `PublicKey` from bytes.
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::{PublicKey, KeyPair};
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    ///
    /// let serialized = keypair.get_public_key().to_bytes();
    /// let deserialized: PublicKey = PublicKey::from_bytes(&serialized).unwrap();
    /// ```
    pub fn from_bytes(data: &[u8]) -> Result<PublicKey, MassaSignatureError> {
        let u64_deserializer = U64VarIntDeserializer::new(Included(0), Included(u64::MAX));
        let (rest, version) = u64_deserializer
            .deserialize::<DeserializeError>(data)
            .map_err(|err| MassaSignatureError::ParsingError(err.to_string()))?;
        match version {
            <PublicKey!["0"]>::VERSION => {
                Ok(PublicKeyVariant!["0"](<PublicKey!["0"]>::from_bytes(rest)?))
            }
            <PublicKey!["1"]>::VERSION => {
                Ok(PublicKeyVariant!["1"](<PublicKey!["1"]>::from_bytes(rest)?))
            }
            <PublicKey!["127"]>::VERSION => Ok(PublicKeyVariant!["127"](
                <PublicKey!["127"]>::from_bytes(rest)?,
            )),
            _ => Err(MassaSignatureError::InvalidVersionError(format!(
                "Unknown PublicKey version: {}",
                version
            ))),
        }
    }
}

#[transition::impl_version(versions("0"))]
#[allow(clippy::derived_hash_with_manual_eq)]
impl std::hash::Hash for PublicKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.ed25519.to_bytes().hash(state);
    }
}

#[transition::impl_version(versions("1"))]
#[allow(clippy::derived_hash_with_manual_eq)]
impl std::hash::Hash for PublicKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.mldsa.hash(state);
    }
}

#[transition::impl_version(versions("127"))]
#[allow(clippy::derived_hash_with_manual_eq)]
impl std::hash::Hash for PublicKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.registered.hash(state);
    }
}

#[transition::impl_version(versions("0", "1", "127"))]
impl PartialOrd for PublicKey {
    fn partial_cmp(&self, other: &PublicKey) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[transition::impl_version(versions("0"))]
impl Ord for PublicKey {
    fn cmp(&self, other: &PublicKey) -> Ordering {
        self.ed25519.to_bytes().cmp(&other.ed25519.to_bytes())
    }
}

#[transition::impl_version(versions("1"))]
impl Ord for PublicKey {
    fn cmp(&self, other: &PublicKey) -> Ordering {
        self.mldsa.cmp(&other.mldsa)
    }
}

#[transition::impl_version(versions("127"))]
impl Ord for PublicKey {
    fn cmp(&self, other: &PublicKey) -> Ordering {
        self.registered.cmp(&other.registered)
    }
}

#[transition::impl_version(versions("0", "1", "127"))]
impl std::fmt::Display for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "{}{}",
            PUBLIC_PREFIX,
            bs58::encode(self.to_bytes()).with_check().into_string()
        )
    }
}

#[transition::impl_version(versions("0", "1", "127"))]
impl std::fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self)
    }
}

#[transition::impl_version(versions("0"), structures("PublicKey", "Signature"))]
impl PublicKey {
    /// Size of a public key
    pub const PUBLIC_KEY_SIZE_BYTES: usize = ed25519_dalek::PUBLIC_KEY_LENGTH;

    /// Return the total length after serialization
    pub fn get_ser_len(&self) -> usize {
        Self::VERSION_VARINT_SIZE_BYTES + Self::PUBLIC_KEY_SIZE_BYTES
    }

    /// Checks if the `Signature` associated with data bytes
    /// was produced with the `KeyPair` associated to given `PublicKey`
    pub fn verify_signature(
        &self,
        hash: &Hash,
        signature: &Signature,
    ) -> Result<(), MassaSignatureError> {
        self.ed25519
            .verify(hash.to_bytes(), &signature.ed25519)
            .map_err(|err| {
                MassaSignatureError::SignatureError(format!(
                    "Signature verification failed: {}",
                    err
                ))
            })
    }

    /// Return the bytes representing the keypair (should be a reference in the future)
    ///
    /// # Example
    /// ```
    /// # use massa_signature::KeyPair;
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let bytes = keypair.to_bytes();
    /// ```
    pub fn to_bytes(&self) -> Vec<u8> {
        let version_serializer = U64VarIntSerializer::new();
        let mut bytes: Vec<u8> =
            Vec::with_capacity(Self::VERSION_VARINT_SIZE_BYTES + Self::PUBLIC_KEY_SIZE_BYTES);
        version_serializer
            .serialize(&Self::VERSION, &mut bytes)
            .unwrap();
        bytes.extend_from_slice(&self.ed25519.to_bytes());
        bytes
    }

    /// Deserialize a `PublicKey` from bytes.
    ///
    /// IMPORTANT: providing more bytes than needed does not result in an error.
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::{PublicKey, KeyPair};
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    ///
    /// let serialized = keypair.get_public_key().to_bytes();
    /// let deserialized: PublicKey = PublicKey::from_bytes(&serialized).unwrap();
    /// ```
    pub fn from_bytes(data: &[u8]) -> Result<PublicKey, MassaSignatureError> {
        if data.len() < Self::PUBLIC_KEY_SIZE_BYTES {
            return Err(MassaSignatureError::ParsingError(
                "public key byte array is of invalid size".to_string(),
            ));
        }
        ed25519_dalek::VerifyingKey::from_bytes(
            &data[..Self::PUBLIC_KEY_SIZE_BYTES].try_into().unwrap(),
        )
        .map(|ed25519| Self { ed25519 })
        .map_err(|err| MassaSignatureError::ParsingError(err.to_string()))
    }
}

#[transition::impl_version(versions("1"), structures("PublicKey", "Signature"))]
impl PublicKey {
    /// Size of a public key
    pub const PUBLIC_KEY_SIZE_BYTES: usize = MLDSA_PUBLIC_KEY_SIZE_BYTES;

    /// Return the total length after serialization
    pub fn get_ser_len(&self) -> usize {
        Self::VERSION_VARINT_SIZE_BYTES + Self::PUBLIC_KEY_SIZE_BYTES
    }

    /// Checks that `signature` is the ML-DSA-65 signature (FIPS 204, empty context)
    /// of the hash bytes under this public key
    pub fn verify_signature(
        &self,
        hash: &Hash,
        signature: &Signature,
    ) -> Result<(), MassaSignatureError> {
        UnparsedPublicKey::new(&ML_DSA_65, self.mldsa.as_slice())
            .verify(hash.to_bytes().as_slice(), signature.mldsa.0.as_slice())
            .map_err(|_| {
                MassaSignatureError::SignatureError(
                    "Signature verification failed: invalid ML-DSA signature".to_string(),
                )
            })
    }

    /// Return the bytes representing the public key: the version, then the key
    pub fn to_bytes(&self) -> Vec<u8> {
        let version_serializer = U64VarIntSerializer::new();
        let mut bytes: Vec<u8> =
            Vec::with_capacity(Self::VERSION_VARINT_SIZE_BYTES + Self::PUBLIC_KEY_SIZE_BYTES);
        version_serializer
            .serialize(&Self::VERSION, &mut bytes)
            .unwrap();
        bytes.extend_from_slice(self.mldsa.as_slice());
        bytes
    }

    /// Deserialize a `PublicKey` from bytes, without the version.
    ///
    /// IMPORTANT: providing more bytes than needed does not result in an error.
    pub fn from_bytes(data: &[u8]) -> Result<PublicKey, MassaSignatureError> {
        if data.len() < Self::PUBLIC_KEY_SIZE_BYTES {
            return Err(MassaSignatureError::ParsingError(
                "public key byte array is of invalid size".to_string(),
            ));
        }
        let bytes: [u8; MLDSA_PUBLIC_KEY_SIZE_BYTES] =
            data[..Self::PUBLIC_KEY_SIZE_BYTES].try_into().unwrap();
        Ok(PublicKey {
            mldsa: Arc::new(bytes),
        })
    }
}

#[transition::impl_version(versions("127"), structures("PublicKey"))]
impl PublicKey {
    /// Size of the reference: the hash of the bytes of the registered key
    pub const PUBLIC_KEY_SIZE_BYTES: usize = HASH_SIZE_BYTES;

    /// Return the total length after serialization
    pub fn get_ser_len(&self) -> usize {
        Self::VERSION_VARINT_SIZE_BYTES + Self::PUBLIC_KEY_SIZE_BYTES
    }

    /// Return the bytes representing the reference: the version, then the hash
    pub fn to_bytes(&self) -> Vec<u8> {
        let version_serializer = U64VarIntSerializer::new();
        let mut bytes: Vec<u8> =
            Vec::with_capacity(Self::VERSION_VARINT_SIZE_BYTES + Self::PUBLIC_KEY_SIZE_BYTES);
        version_serializer
            .serialize(&Self::VERSION, &mut bytes)
            .unwrap();
        bytes.extend_from_slice(self.registered.to_bytes());
        bytes
    }

    /// Deserialize a reference from bytes, without the version.
    ///
    /// IMPORTANT: providing more bytes than needed does not result in an error.
    pub fn from_bytes(data: &[u8]) -> Result<PublicKey, MassaSignatureError> {
        if data.len() < Self::PUBLIC_KEY_SIZE_BYTES {
            return Err(MassaSignatureError::ParsingError(
                "public key registry reference byte array is of invalid size".to_string(),
            ));
        }
        let bytes: [u8; HASH_SIZE_BYTES] = data[..Self::PUBLIC_KEY_SIZE_BYTES].try_into().unwrap();
        Ok(PublicKey {
            registered: Hash::from_bytes(&bytes),
        })
    }
}

/// Deserializer for `PublicKey`
#[derive(Default, Clone)]
pub struct PublicKeyDeserializer;

impl PublicKeyDeserializer {
    /// Creates a `PublicKeyDeserializer`
    pub const fn new() -> Self {
        Self
    }
}

impl Deserializer<PublicKey> for PublicKeyDeserializer {
    /// ```
    /// use massa_signature::{PublicKey, PublicKeyDeserializer, KeyPair};
    /// use massa_serialization::{DeserializeError, Deserializer};
    /// use massa_hash::Hash;
    ///
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let public_key = keypair.get_public_key();
    /// let serialized = public_key.to_bytes();
    /// let (rest, deser_public_key) = PublicKeyDeserializer::new().deserialize::<DeserializeError>(&serialized).unwrap();
    /// assert!(rest.is_empty());
    /// assert_eq!(keypair.get_public_key(), deser_public_key);
    /// ```
    fn deserialize<'a, E: ParseError<&'a [u8]> + ContextError<&'a [u8]>>(
        &self,
        buffer: &'a [u8],
    ) -> IResult<&'a [u8], PublicKey, E> {
        let public_key = PublicKey::from_bytes(buffer).map_err(|_| {
            nom::Err::Error(ParseError::from_error_kind(
                buffer,
                nom::error::ErrorKind::Fail,
            ))
        })?;
        // Safe because the signature deserialization succeeded
        Ok((&buffer[public_key.get_ser_len()..], public_key))
    }
}

impl ::serde::Serialize for PublicKey {
    /// `::serde::Serialize` trait for `PublicKey`
    /// if the serializer is human readable,
    /// serialization is done using `serialize_bs58_check`
    /// else, it uses `serialize_binary`
    ///
    /// # Example
    ///
    /// Human readable serialization :
    /// ```
    /// # use massa_signature::KeyPair;
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let serialized: String = serde_json::to_string(&keypair.get_public_key()).unwrap();
    /// ```
    ///
    fn serialize<S: ::serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(&self.to_string())
    }
}

impl<'de> ::serde::Deserialize<'de> for PublicKey {
    /// `::serde::Deserialize` trait for `PublicKey`
    /// if the deserializer is human readable,
    /// deserialization is done using `deserialize_bs58_check`
    /// else, it uses `deserialize_binary`
    ///
    /// # Example
    ///
    /// Human readable deserialization :
    /// ```
    /// # use massa_signature::{PublicKey, KeyPair};
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    ///
    /// let serialized = serde_json::to_string(&keypair.get_public_key()).unwrap();
    /// let deserialized: PublicKey = serde_json::from_str(&serialized).unwrap();
    /// ```
    ///
    fn deserialize<D: ::serde::Deserializer<'de>>(d: D) -> Result<PublicKey, D::Error> {
        struct Base58CheckVisitor;

        impl<'de> ::serde::de::Visitor<'de> for Base58CheckVisitor {
            type Value = PublicKey;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("an ASCII base58check string")
            }

            fn visit_bytes<E>(self, v: &[u8]) -> Result<Self::Value, E>
            where
                E: ::serde::de::Error,
            {
                if let Ok(v_str) = std::str::from_utf8(v) {
                    PublicKey::from_str(v_str).map_err(E::custom)
                } else {
                    Err(E::invalid_value(::serde::de::Unexpected::Bytes(v), &self))
                }
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: ::serde::de::Error,
            {
                PublicKey::from_str(v).map_err(E::custom)
            }
        }
        d.deserialize_str(Base58CheckVisitor)
    }
}

#[allow(missing_docs)]
/// Signature generated from a message and a `KeyPair`.
///
/// * version 0: Ed25519
/// * version 1: ML-DSA-65 (FIPS 204), post-quantum
#[transition::versioned(versions("0", "1"))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Signature {
    #[transition::field(versions("0"))]
    ed25519: ed25519_dalek::Signature,
    #[transition::field(versions("1"))]
    mldsa: MlDsaSignatureBytes,
}

#[transition::impl_version(versions("0"), structures("Signature"))]
impl Signature {
    /// Size of a signature
    pub const SIGNATURE_SIZE_BYTES: usize = ed25519_dalek::SIGNATURE_LENGTH;
}

#[transition::impl_version(versions("1"), structures("Signature"))]
impl Signature {
    /// Size of a signature
    pub const SIGNATURE_SIZE_BYTES: usize = MLDSA_SIGNATURE_SIZE_BYTES;
}

impl std::fmt::Display for Signature {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Signature::SignatureV0(signature) => signature.fmt(f),
            Signature::SignatureV1(signature) => signature.fmt(f),
        }
    }
}

impl FromStr for Signature {
    type Err = MassaSignatureError;

    /// # Example
    /// ```
    /// # use massa_signature::{KeyPair, Signature};
    /// # use massa_hash::Hash;
    /// # use std::str::FromStr;
    ///
    /// let hash = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = KeyPair::generate(0).unwrap().sign(&hash).unwrap();
    /// let string = signature.to_string();
    /// let signature_2 = Signature::from_str(&string).unwrap();
    /// assert_eq!(signature, signature_2);
    /// ```
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let data = s.chars().collect::<String>();
        let decoded_bs58_check = bs58::decode(data)
            .with_check(None)
            .into_vec()
            .map_err(|_| MassaSignatureError::ParsingError(format!("bad signature bs58: {}", s)))?;
        Signature::from_bytes(&decoded_bs58_check)
    }
}

impl Signature {
    /// Get the version of the given Signature
    pub fn get_version(&self) -> u64 {
        match self {
            Signature::SignatureV0(_) => <Signature!["0"]>::VERSION,
            Signature::SignatureV1(_) => <Signature!["1"]>::VERSION,
        }
    }

    /// Serialize a `Signature` using `bs58` encoding with checksum.
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::KeyPair;
    /// # use massa_hash::Hash;
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    ///
    /// let serialized: String = signature.to_bs58_check();
    /// ```
    pub fn to_bs58_check(&self) -> String {
        match self {
            Signature::SignatureV0(signature) => signature.to_bs58_check(),
            Signature::SignatureV1(signature) => signature.to_bs58_check(),
        }
    }

    /// Deserialize a `Signature` using `bs58` encoding with checksum.
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::{KeyPair, Signature};
    /// # use massa_hash::Hash;
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    ///
    /// let serialized: String = signature.to_bs58_check();
    /// let deserialized: Signature = Signature::from_bs58_check(&serialized).unwrap();
    /// ```
    pub fn from_bs58_check(data: &str) -> Result<Signature, MassaSignatureError> {
        bs58::decode(data)
            .with_check(None)
            .into_vec()
            .map_err(|err| {
                MassaSignatureError::ParsingError(format!(
                    "signature bs58_check parsing error: {}",
                    err
                ))
            })
            .and_then(|signature| Signature::from_bytes(signature.as_slice()))
    }

    /// Return the total length after serialization
    pub fn get_ser_len(&self) -> usize {
        match self {
            Signature::SignatureV0(signature) => signature.get_ser_len(),
            Signature::SignatureV1(signature) => signature.get_ser_len(),
        }
    }

    /// Serialize a Signature into bytes.
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::KeyPair;
    /// # use massa_hash::Hash;
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    ///
    /// let serialized = signature.to_bytes();
    /// ```
    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            Signature::SignatureV0(signature) => signature.to_bytes(),
            Signature::SignatureV1(signature) => signature.to_bytes(),
        }
    }

    /// Deserialize a Signature from bytes.
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::{KeyPair, Signature};
    /// # use massa_hash::Hash;
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    ///
    /// let serialized = signature.to_bytes();
    /// let deserialized: Signature = Signature::from_bytes(&serialized).unwrap();
    /// ```
    pub fn from_bytes(data: &[u8]) -> Result<Self, MassaSignatureError> {
        let u64_deserializer = U64VarIntDeserializer::new(Included(0), Included(u64::MAX));
        let (rest, version) = u64_deserializer
            .deserialize::<DeserializeError>(data)
            .map_err(|err| MassaSignatureError::ParsingError(err.to_string()))?;
        match version {
            <Signature!["0"]>::VERSION => {
                Ok(SignatureVariant!["0"](<Signature!["0"]>::from_bytes(rest)?))
            }
            <Signature!["1"]>::VERSION => {
                Ok(SignatureVariant!["1"](<Signature!["1"]>::from_bytes(rest)?))
            }
            _ => Err(MassaSignatureError::InvalidVersionError(format!(
                "Unknown signature version: {}",
                version
            ))),
        }
    }
}

#[transition::impl_version(versions("0", "1"))]
impl std::fmt::Display for Signature {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.to_bs58_check())
    }
}

#[transition::impl_version(versions("0"), structures("Signature"))]
impl Signature {
    /// Serialize a `Signature` using `bs58` encoding with checksum.
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::KeyPair;
    /// # use massa_hash::Hash;
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    ///
    /// let serialized: String = signature.to_bs58_check();
    /// ```
    pub fn to_bs58_check(&self) -> String {
        bs58::encode(self.to_bytes()).with_check().into_string()
    }

    /// Return the total length after serialization
    pub fn get_ser_len(&self) -> usize {
        Self::VERSION_VARINT_SIZE_BYTES + Self::SIGNATURE_SIZE_BYTES
    }

    /// Serialize a Signature into bytes.
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::KeyPair;
    /// # use massa_hash::Hash;
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    ///
    /// let serialized = signature.to_bytes();
    /// ```
    pub fn to_bytes(&self) -> Vec<u8> {
        let version_serializer = U64VarIntSerializer::new();
        let mut bytes: Vec<u8> =
            Vec::with_capacity(Self::VERSION_VARINT_SIZE_BYTES + Self::SIGNATURE_SIZE_BYTES);
        version_serializer
            .serialize(&Self::VERSION, &mut bytes)
            .unwrap();
        bytes.extend_from_slice(&self.ed25519.to_bytes());
        bytes
    }

    /// Deserialize a Signature from bytes.
    ///
    /// IMPORTANT: providing more bytes than needed does not result in an error.
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::{KeyPair, Signature};
    /// # use massa_hash::Hash;
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    ///
    /// let serialized = signature.to_bytes();
    /// let deserialized: Signature = Signature::from_bytes(&serialized).unwrap();
    /// ```
    pub fn from_bytes(data: &[u8]) -> Result<Signature, MassaSignatureError> {
        if data.len() < Self::SIGNATURE_SIZE_BYTES {
            return Err(MassaSignatureError::ParsingError(
                "signature byte array is of invalid size".to_string(),
            ));
        }
        Ok(Signature {
            ed25519: ed25519_dalek::Signature::from_bytes(
                &data[..Self::SIGNATURE_SIZE_BYTES].try_into().unwrap(),
            ),
        })
    }

    /// Deserialize a `Signature` using `bs58` encoding with checksum.
    ///
    /// # Example
    ///  ```
    /// # use massa_signature::{KeyPair, Signature};
    /// # use massa_hash::Hash;
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    ///
    /// let serialized: String = signature.to_bs58_check();
    /// let deserialized: Signature = Signature::from_bs58_check(&serialized).unwrap();
    /// ```
    pub fn from_bs58_check(data: &str) -> Result<Signature, MassaSignatureError> {
        bs58::decode(data)
            .with_check(None)
            .into_vec()
            .map_err(|err| {
                MassaSignatureError::ParsingError(format!(
                    "signature bs58_check parsing error: {}",
                    err
                ))
            })
            .and_then(|signature_bytes: Vec<u8>| Signature::from_bytes(&signature_bytes))
    }
}

#[transition::impl_version(versions("1"), structures("Signature"))]
impl Signature {
    /// Serialize a `Signature` using `bs58` encoding with checksum.
    pub fn to_bs58_check(&self) -> String {
        bs58::encode(self.to_bytes()).with_check().into_string()
    }

    /// Return the total length after serialization
    pub fn get_ser_len(&self) -> usize {
        Self::VERSION_VARINT_SIZE_BYTES + Self::SIGNATURE_SIZE_BYTES
    }

    /// Serialize a Signature into bytes: the version, then the signature
    pub fn to_bytes(&self) -> Vec<u8> {
        let version_serializer = U64VarIntSerializer::new();
        let mut bytes: Vec<u8> =
            Vec::with_capacity(Self::VERSION_VARINT_SIZE_BYTES + Self::SIGNATURE_SIZE_BYTES);
        version_serializer
            .serialize(&Self::VERSION, &mut bytes)
            .unwrap();
        bytes.extend_from_slice(self.mldsa.0.as_slice());
        bytes
    }

    /// Deserialize a Signature from bytes, without the version.
    ///
    /// IMPORTANT: providing more bytes than needed does not result in an error.
    pub fn from_bytes(data: &[u8]) -> Result<Signature, MassaSignatureError> {
        if data.len() < Self::SIGNATURE_SIZE_BYTES {
            return Err(MassaSignatureError::ParsingError(
                "signature byte array is of invalid size".to_string(),
            ));
        }
        let bytes: [u8; MLDSA_SIGNATURE_SIZE_BYTES] =
            data[..Self::SIGNATURE_SIZE_BYTES].try_into().unwrap();
        Ok(Signature {
            mldsa: MlDsaSignatureBytes(Arc::new(bytes)),
        })
    }
}

impl ::serde::Serialize for Signature {
    /// `::serde::Serialize` trait for `Signature`
    /// if the serializer is human readable,
    /// serialization is done using `to_bs58_check`
    /// else, it uses `to_bytes`
    ///
    /// # Example
    ///
    /// Human readable serialization :
    /// ```
    /// # use massa_signature::{KeyPair, Signature};
    /// # use massa_hash::Hash;
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    ///
    /// let serialized: String = serde_json::to_string(&signature).unwrap();
    /// ```
    ///
    fn serialize<S: ::serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if s.is_human_readable() {
            s.collect_str(&self.to_bs58_check())
        } else {
            s.serialize_bytes(self.to_bytes().as_ref())
        }
    }
}

impl<'de> ::serde::Deserialize<'de> for Signature {
    /// `::serde::Deserialize` trait for `Signature`
    /// if the deserializer is human readable,
    /// deserialization is done using `from_bs58_check`
    /// else, it uses `from_bytes`
    ///
    /// # Example
    ///
    /// Human readable deserialization :
    /// ```
    /// # use massa_signature::{KeyPair, Signature};
    /// # use massa_hash::Hash;
    /// # use serde::{Deserialize, Serialize};
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    ///
    /// let serialized = serde_json::to_string(&signature).unwrap();
    /// let deserialized: Signature = serde_json::from_str(&serialized).unwrap();
    /// ```
    ///
    fn deserialize<D: ::serde::Deserializer<'de>>(d: D) -> Result<Signature, D::Error> {
        if d.is_human_readable() {
            struct SignatureVisitor;

            impl<'de> ::serde::de::Visitor<'de> for SignatureVisitor {
                type Value = Signature;

                fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                    formatter.write_str("an ASCII base58check string")
                }

                fn visit_bytes<E>(self, v: &[u8]) -> Result<Self::Value, E>
                where
                    E: ::serde::de::Error,
                {
                    if let Ok(v_str) = std::str::from_utf8(v) {
                        Signature::from_str(v_str).map_err(E::custom)
                    } else {
                        Err(E::invalid_value(::serde::de::Unexpected::Bytes(v), &self))
                    }
                }

                fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
                where
                    E: ::serde::de::Error,
                {
                    Signature::from_str(v).map_err(E::custom)
                }
            }
            d.deserialize_str(SignatureVisitor)
        } else {
            struct BytesVisitor;

            impl<'de> ::serde::de::Visitor<'de> for BytesVisitor {
                type Value = Signature;

                fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                    formatter.write_str("a bytestring")
                }

                fn visit_bytes<E>(self, v: &[u8]) -> Result<Self::Value, E>
                where
                    E: ::serde::de::Error,
                {
                    Signature::from_bytes(v).map_err(E::custom)
                }
            }

            d.deserialize_bytes(BytesVisitor)
        }
    }
}

/// Serializer for `Signature`
#[derive(Default)]
pub struct SignatureDeserializer;

impl SignatureDeserializer {
    /// Creates a `SignatureDeserializer`
    pub const fn new() -> Self {
        Self
    }
}

impl Deserializer<Signature> for SignatureDeserializer {
    /// ```
    /// use massa_signature::{Signature, SignatureDeserializer, KeyPair};
    /// use massa_serialization::{DeserializeError, Deserializer};
    /// use massa_hash::Hash;
    ///
    /// let keypair = KeyPair::generate(0).unwrap();
    /// let data = Hash::compute_from("Hello World!".as_bytes());
    /// let signature = keypair.sign(&data).unwrap();
    /// let serialized = signature.to_bytes();
    /// let (rest, deser_signature) = SignatureDeserializer::new().deserialize::<DeserializeError>(&serialized).unwrap();
    /// assert!(rest.is_empty());
    /// assert_eq!(signature, deser_signature);
    /// ```
    fn deserialize<'a, E: ParseError<&'a [u8]> + ContextError<&'a [u8]>>(
        &self,
        buffer: &'a [u8],
    ) -> IResult<&'a [u8], Signature, E> {
        let signature = Signature::from_bytes(buffer).map_err(|_| {
            nom::Err::Error(ParseError::from_error_kind(
                buffer,
                nom::error::ErrorKind::Fail,
            ))
        })?;
        // Safe because the signature deserialization succeeded
        Ok((&buffer[signature.get_ser_len()..], signature))
    }
}

/// Verifies a batch of signatures.
///
/// Ed25519 entries (version 0) are verified together as one batch. Entries of the other
/// versions have no batch verification and are verified one by one.
pub fn verify_signature_batch(
    batch: &[(Hash, Signature, PublicKey)],
) -> Result<(), MassaSignatureError> {
    // nothing to verify
    if batch.is_empty() {
        return Ok(());
    }

    // normal verif is fastest for size 1 batches
    if batch.len() == 1 {
        let (hash, signature, public_key) = &batch[0];
        return public_key.verify_signature(hash, signature);
    }

    // otherwise, use batch verification for the Ed25519 entries
    let mut hashes = Vec::with_capacity(batch.len());
    let mut signatures = Vec::with_capacity(batch.len());
    let mut public_keys = Vec::with_capacity(batch.len());

    for (hash, signature_, public_key_) in batch.iter() {
        match (signature_, public_key_) {
            (Signature::SignatureV0(s), PublicKey::PublicKeyV0(pk)) => {
                hashes.push(hash.to_bytes().as_slice());
                signatures.push(s.ed25519);
                public_keys.push(pk.ed25519);
            }
            // no batch verification for the other versions
            _ => public_key_.verify_signature(hash, signature_)?,
        }
    }

    match hashes.len() {
        0 => Ok(()),
        1 => public_keys[0]
            .verify(hashes[0], &signatures[0])
            .map_err(|err| {
                MassaSignatureError::SignatureError(format!(
                    "Signature verification failed: {}",
                    err
                ))
            }),
        _ => ed25519_dalek::verify_batch(&hashes, signatures.as_slice(), public_keys.as_slice())
            .map_err(|err| {
                MassaSignatureError::SignatureError(format!(
                    "Batch signature verification failed: {}",
                    err
                ))
            }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use massa_hash::Hash;
    use serial_test::serial;

    #[test]
    #[serial]
    fn test_example() {
        let keypair = KeyPair::generate(0).unwrap();
        let message = "Hello World!".as_bytes();
        let hash = Hash::compute_from(message);
        let signature = keypair.sign(&hash).unwrap();
        assert!(keypair
            .get_public_key()
            .verify_signature(&hash, &signature)
            .is_ok())
    }

    #[test]
    #[serial]
    fn test_serde_keypair() {
        let keypair = KeyPair::generate(0).unwrap();
        let serialized = serde_json::to_string(&keypair).expect("could not serialize keypair");
        let deserialized: KeyPair =
            serde_json::from_str(&serialized).expect("could not deserialize keypair");

        match (keypair, deserialized) {
            (KeyPair::KeyPairV0(keypair), KeyPair::KeyPairV0(deserialized)) => {
                assert_eq!(
                    keypair.ed25519.to_keypair_bytes(),
                    deserialized.ed25519.to_keypair_bytes()
                );
            }
            _ => panic!("unexpected keypair version"),
        }
    }

    #[test]
    #[serial]
    fn test_serde_public_key() {
        let keypair = KeyPair::generate(0).unwrap();
        let public_key = keypair.get_public_key();
        let serialized =
            serde_json::to_string(&public_key).expect("Could not serialize public key");
        let deserialized =
            serde_json::from_str(&serialized).expect("could not deserialize public key");
        assert_eq!(public_key, deserialized);
    }

    #[test]
    #[serial]
    fn test_serde_signature() {
        let keypair = KeyPair::generate(0).unwrap();
        let message = "Hello World!".as_bytes();
        let hash = Hash::compute_from(message);
        let signature = keypair.sign(&hash).unwrap();
        let serialized =
            serde_json::to_string(&signature).expect("could not serialize signature key");
        let deserialized =
            serde_json::from_str(&serialized).expect("could not deserialize signature key");
        assert_eq!(signature, deserialized);
    }

    #[test]
    #[serial]
    fn test_v1_sign_verify_and_sizes() {
        let keypair = KeyPair::generate(1).unwrap();
        assert_eq!(keypair.get_version(), 1);
        let hash = Hash::compute_from("Hello World!".as_bytes());
        let signature = keypair.sign(&hash).unwrap();
        let public_key = keypair.get_public_key();
        assert!(public_key.verify_signature(&hash, &signature).is_ok());

        // the signature does not verify another message
        let other_hash = Hash::compute_from("Hello World?".as_bytes());
        assert!(public_key
            .verify_signature(&other_hash, &signature)
            .is_err());
        // nor under another key
        let other_public_key = KeyPair::generate(1).unwrap().get_public_key();
        assert!(other_public_key
            .verify_signature(&hash, &signature)
            .is_err());

        // serialized sizes: the version, then the ML-DSA-65 sizes of FIPS 204
        assert_eq!(keypair.to_bytes().len(), 1 + 32);
        assert_eq!(keypair.get_ser_len(), 1 + 32);
        assert_eq!(public_key.to_bytes().len(), 1 + 1952);
        assert_eq!(public_key.get_ser_len(), 1 + 1952);
        assert_eq!(signature.to_bytes().len(), 1 + 3309);
        assert_eq!(signature.get_ser_len(), 1 + 3309);
        assert_eq!(keypair.to_bytes()[0], 1);
        assert_eq!(public_key.to_bytes()[0], 1);
        assert_eq!(signature.to_bytes()[0], 1);
    }

    #[test]
    #[serial]
    fn test_v1_known_answer_key_generation() {
        // FIPS 204 key generation is deterministic in the seed: any implementation must
        // derive this public key. Seed and public key (its first and last 32 bytes) are
        // from the Wycheproof vectors, `mldsa_65_sign_seed_test.json`, first group.
        let mut bytes = vec![1u8];
        bytes.extend_from_slice(&[0x2a; 32]);
        let public_key = KeyPair::from_bytes(&bytes)
            .unwrap()
            .get_public_key()
            .to_bytes();
        let hex = |data: &[u8]| {
            data.iter()
                .map(|b| format!("{:02x}", b))
                .collect::<String>()
        };
        assert_eq!(
            hex(&public_key[1..33]),
            "f5408337d0fee65c28851226a5fa81b58464632c78e2a9bef70d330f2e3a5f74"
        );
        assert_eq!(
            hex(&public_key[public_key.len() - 32..]),
            "f47c4f219d3a2cb0176bc2236455123c1c5da714ad29d580fb194f87173a18dc"
        );
    }

    #[test]
    #[serial]
    fn test_v1_round_trips() {
        let keypair = KeyPair::generate(1).unwrap();
        let public_key = keypair.get_public_key();
        let hash = Hash::compute_from("Hello World!".as_bytes());
        let signature = keypair.sign(&hash).unwrap();

        // keypair: bytes, string, serde. The secret is the seed, as short as a version 0 one.
        let from_bytes = KeyPair::from_bytes(&keypair.to_bytes()).unwrap();
        assert_eq!(from_bytes.get_public_key(), public_key);
        let from_string = KeyPair::from_str(&keypair.to_string()).unwrap();
        assert_eq!(from_string.get_public_key(), public_key);
        assert_eq!(from_string.get_version(), 1);
        assert_eq!(
            keypair.to_bytes().len(),
            KeyPair::generate(0).unwrap().to_bytes().len()
        );
        let from_serde: KeyPair =
            serde_json::from_str(&serde_json::to_string(&keypair).unwrap()).unwrap();
        assert_eq!(from_serde.get_public_key(), public_key);
        // a key pair rebuilt from the seed signs for the same public key
        let other_signature = from_serde.sign(&hash).unwrap();
        assert!(public_key.verify_signature(&hash, &other_signature).is_ok());

        // public key: bytes, deserializer with trailing data, string, serde
        assert_eq!(
            PublicKey::from_bytes(&public_key.to_bytes()).unwrap(),
            public_key
        );
        let mut buffer = public_key.to_bytes();
        buffer.extend_from_slice(&[7, 7, 7]);
        let (rest, deserialized) = PublicKeyDeserializer::new()
            .deserialize::<DeserializeError>(&buffer)
            .unwrap();
        assert_eq!(rest, &[7, 7, 7]);
        assert_eq!(deserialized, public_key);
        assert_eq!(
            PublicKey::from_str(&public_key.to_string()).unwrap(),
            public_key
        );
        let from_serde: PublicKey =
            serde_json::from_str(&serde_json::to_string(&public_key).unwrap()).unwrap();
        assert_eq!(from_serde, public_key);

        // signature: bytes, deserializer with trailing data, string, serde
        assert_eq!(
            Signature::from_bytes(&signature.to_bytes()).unwrap(),
            signature
        );
        let mut buffer = signature.to_bytes();
        buffer.extend_from_slice(&[7, 7, 7]);
        let (rest, deserialized) = SignatureDeserializer::new()
            .deserialize::<DeserializeError>(&buffer)
            .unwrap();
        assert_eq!(rest, &[7, 7, 7]);
        assert_eq!(deserialized, signature);
        assert_eq!(
            Signature::from_str(&signature.to_string()).unwrap(),
            signature
        );
        let from_serde: Signature =
            serde_json::from_str(&serde_json::to_string(&signature).unwrap()).unwrap();
        assert_eq!(from_serde, signature);

        // truncated data is refused
        assert!(PublicKey::from_bytes(&public_key.to_bytes()[..1952]).is_err());
        assert!(Signature::from_bytes(&signature.to_bytes()[..3309]).is_err());
        assert!(KeyPair::from_bytes(&keypair.to_bytes()[..32]).is_err());
    }

    #[test]
    #[serial]
    fn test_versions_do_not_mix() {
        let hash = Hash::compute_from("Hello World!".as_bytes());
        let keypair_v0 = KeyPair::generate(0).unwrap();
        let keypair_v1 = KeyPair::generate(1).unwrap();
        let signature_v0 = keypair_v0.sign(&hash).unwrap();
        let signature_v1 = keypair_v1.sign(&hash).unwrap();
        assert!(keypair_v0
            .get_public_key()
            .verify_signature(&hash, &signature_v1)
            .is_err());
        assert!(keypair_v1
            .get_public_key()
            .verify_signature(&hash, &signature_v0)
            .is_err());
        assert_ne!(keypair_v0.get_public_key(), keypair_v1.get_public_key());

        // public keys of the two versions sort by version first
        let mut keys = std::collections::BTreeSet::new();
        keys.insert(keypair_v1.get_public_key());
        keys.insert(keypair_v0.get_public_key());
        assert_eq!(keys.first(), Some(&keypair_v0.get_public_key()));
    }

    #[test]
    #[serial]
    fn test_unknown_version_is_refused() {
        assert!(KeyPair::generate(2).is_err());
        let mut bytes = vec![2u8];
        bytes.extend_from_slice(&[0u8; 4000]);
        assert!(KeyPair::from_bytes(&bytes).is_err());
        assert!(PublicKey::from_bytes(&bytes).is_err());
        assert!(Signature::from_bytes(&bytes).is_err());
    }

    #[test]
    #[serial]
    fn test_public_key_registry_reference() {
        let hash = Hash::compute_from("Hello World!".as_bytes());
        for version in [0u64, 1] {
            let keypair = KeyPair::generate(version).unwrap();
            let public_key = keypair.get_public_key();
            let reference = public_key.registry_reference();

            // the reference is the hash of the bytes of the key, behind its own version
            assert!(!public_key.is_registry_reference());
            assert!(public_key.registry_reference_hash().is_none());
            assert!(reference.is_registry_reference());
            assert_eq!(
                reference.get_version(),
                PUBLIC_KEY_REGISTRY_REFERENCE_VERSION
            );
            assert_eq!(
                reference.registry_reference_hash(),
                Some(Hash::compute_from(&public_key.to_bytes()))
            );
            let bytes = reference.to_bytes();
            assert_eq!(bytes.len(), 1 + HASH_SIZE_BYTES);
            assert_eq!(bytes.len(), reference.get_ser_len());
            assert_eq!(bytes[0], PUBLIC_KEY_REGISTRY_REFERENCE_VERSION as u8);
            assert_eq!(
                &bytes[1..],
                Hash::compute_from(&public_key.to_bytes()).to_bytes()
            );

            // it refers to that key only, and the reference of a reference is itself
            assert!(reference.is_registry_reference_to(&public_key));
            assert!(!reference
                .is_registry_reference_to(&KeyPair::generate(version).unwrap().get_public_key()));
            assert!(!reference.is_registry_reference_to(&reference));
            assert!(!public_key.is_registry_reference_to(&public_key));
            assert_eq!(reference.registry_reference(), reference);
            assert_ne!(reference, public_key);

            // round trips: bytes, deserializer, string, JSON
            assert_eq!(PublicKey::from_bytes(&bytes).unwrap(), reference);
            let mut buffer = bytes.clone();
            buffer.extend_from_slice(&[7u8; 3]);
            let (rest, deserialized) = PublicKeyDeserializer::new()
                .deserialize::<DeserializeError>(&buffer)
                .unwrap();
            assert_eq!(rest, &[7u8; 3]);
            assert_eq!(deserialized, reference);
            assert_eq!(
                PublicKey::from_str(&reference.to_string()).unwrap(),
                reference
            );
            let json = serde_json::to_string(&reference).unwrap();
            assert_eq!(serde_json::from_str::<PublicKey>(&json).unwrap(), reference);
            assert!(PublicKey::from_bytes(&bytes[..bytes.len() - 1]).is_err());

            // a reference verifies nothing, alone or in a batch
            let signature = keypair.sign(&hash).unwrap();
            public_key.verify_signature(&hash, &signature).unwrap();
            assert!(reference.verify_signature(&hash, &signature).is_err());
            assert!(verify_signature_batch(&[
                (hash, signature.clone(), public_key.clone()),
                (hash, signature.clone(), reference.clone()),
                (hash, signature.clone(), public_key.clone()),
            ])
            .is_err());
        }
    }

    #[test]
    #[serial]
    fn test_batch_with_both_versions() {
        let entry = |version: u64, message: &str| {
            let keypair = KeyPair::generate(version).unwrap();
            let hash = Hash::compute_from(message.as_bytes());
            let signature = keypair.sign(&hash).unwrap();
            (hash, signature, keypair.get_public_key())
        };
        let batch = vec![
            entry(0, "a"),
            entry(1, "b"),
            entry(0, "c"),
            entry(1, "d"),
            entry(0, "e"),
        ];
        assert!(verify_signature_batch(&batch).is_ok());
        // batches of one version, and of one entry
        assert!(verify_signature_batch(&[entry(1, "f"), entry(1, "g")]).is_ok());
        assert!(verify_signature_batch(&[entry(1, "h"), entry(0, "i")]).is_ok());
        assert!(verify_signature_batch(&[entry(1, "j")]).is_ok());

        // one wrong version 1 entry fails the batch
        let mut wrong = batch.clone();
        wrong[1].0 = Hash::compute_from("z".as_bytes());
        assert!(verify_signature_batch(&wrong).is_err());
        // one wrong version 0 entry fails the batch
        let mut wrong = batch.clone();
        wrong[2].0 = Hash::compute_from("z".as_bytes());
        assert!(verify_signature_batch(&wrong).is_err());
        // a single wrong version 0 entry among version 1 entries fails the batch
        let mut wrong = vec![entry(1, "k"), entry(0, "l"), entry(1, "m")];
        wrong[1].0 = Hash::compute_from("z".as_bytes());
        assert!(verify_signature_batch(&wrong).is_err());
    }
}
