use std::{fmt::Display, hash::Hash, str::FromStr};

use massa_hash::Hash as MassaHash;
use massa_serialization::{Deserializer, Serializer};
use massa_signature::{KeyPair, PublicKey, PublicKeyDeserializer, PublicKeyV0, Signature};
use peernet::peer_id::PeerId as PeernetPeerId;

use crate::ProtocolError;

/// Identity of a node on the network: the public key of its node key pair.
///
/// A node key pair is a version 0 (Ed25519) key pair: the handshake and the bootstrap
/// exchange carry version 0 signatures of a fixed size. A public key of another version
/// is not a peer id, whatever the active MIPs.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Copy)]
pub struct PeerId {
    public_key: PublicKeyV0,
}

impl PeerId {
    /// Peer id of the public key of a node key pair.
    ///
    /// Panics if the key is not a version 0 key: use it only with keys known to be node
    /// keys, and [`PeerId::try_from_public_key`] with a key received from outside.
    pub fn from_public_key(public_key: PublicKey) -> Self {
        Self::try_from_public_key(public_key).expect("a node public key is a version 0 key")
    }

    /// Peer id of a public key. Fails if the key is not a version 0 key.
    pub fn try_from_public_key(public_key: PublicKey) -> Result<Self, ProtocolError> {
        match public_key {
            PublicKey::PublicKeyV0(public_key) => Ok(Self { public_key }),
            _ => Err(ProtocolError::GeneralProtocolError(
                "a peer id is a version 0 public key".to_string(),
            )),
        }
    }

    pub fn get_public_key(&self) -> PublicKey {
        PublicKey::PublicKeyV0(self.public_key)
    }

    pub fn verify_signature(
        &self,
        hash: &MassaHash,
        signature: &Signature,
    ) -> Result<(), ProtocolError> {
        self.get_public_key()
            .verify_signature(hash, signature)
            .map_err(|err| ProtocolError::GeneralProtocolError(err.to_string()))
    }
}

impl FromStr for PeerId {
    type Err = ProtocolError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let public_key = PublicKey::from_str(s)
            .map_err(|err| ProtocolError::GeneralProtocolError(err.to_string()))?;
        Self::try_from_public_key(public_key)
    }
}

impl Display for PeerId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.public_key.fmt(f)
    }
}

impl PeernetPeerId for PeerId {
    fn generate() -> Self {
        Self::from_public_key(KeyPair::generate(0).unwrap().get_public_key())
    }
}

#[derive(Default, Clone)]
pub struct PeerIdSerializer {}

impl PeerIdSerializer {
    pub fn new() -> Self {
        Self {}
    }
}

impl Serializer<PeerId> for PeerIdSerializer {
    fn serialize(
        &self,
        value: &PeerId,
        buffer: &mut Vec<u8>,
    ) -> Result<(), massa_serialization::SerializeError> {
        buffer.extend_from_slice(&value.public_key.to_bytes());
        Ok(())
    }
}

#[derive(Default, Clone)]
pub struct PeerIdDeserializer {
    public_key_deserializer: PublicKeyDeserializer,
}

impl PeerIdDeserializer {
    pub fn new() -> Self {
        PeerIdDeserializer {
            public_key_deserializer: PublicKeyDeserializer::new(),
        }
    }
}

impl Deserializer<PeerId> for PeerIdDeserializer {
    fn deserialize<'a, E: nom::error::ParseError<&'a [u8]> + nom::error::ContextError<&'a [u8]>>(
        &self,
        buffer: &'a [u8],
    ) -> nom::IResult<&'a [u8], PeerId, E> {
        let (rest, public_key) = self.public_key_deserializer.deserialize(buffer)?;
        let peer_id = PeerId::try_from_public_key(public_key).map_err(|_| {
            nom::Err::Error(E::from_error_kind(buffer, nom::error::ErrorKind::Fail))
        })?;
        Ok((rest, peer_id))
    }
}

impl ::serde::Serialize for PeerId {
    /// `::serde::Serialize` trait for `PeerId`
    ///
    fn serialize<S: ::serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(&self.to_string())
    }
}

impl<'de> ::serde::Deserialize<'de> for PeerId {
    /// `::serde::Deserialize` trait for `PeerId`
    fn deserialize<D: ::serde::Deserializer<'de>>(d: D) -> Result<PeerId, D::Error> {
        struct Base58CheckVisitor;

        impl<'de> ::serde::de::Visitor<'de> for Base58CheckVisitor {
            type Value = PeerId;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("an ASCII base58check string")
            }

            fn visit_bytes<E>(self, v: &[u8]) -> Result<Self::Value, E>
            where
                E: ::serde::de::Error,
            {
                if let Ok(v_str) = std::str::from_utf8(v) {
                    PeerId::from_str(v_str).map_err(E::custom)
                } else {
                    Err(E::invalid_value(::serde::de::Unexpected::Bytes(v), &self))
                }
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: ::serde::de::Error,
            {
                PeerId::from_str(v).map_err(E::custom)
            }
        }
        d.deserialize_str(Base58CheckVisitor)
    }
}
