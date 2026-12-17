// Copyright (c) 2022 MASSA LABS <info@massa.net>

use core_models::address::Address;
use displaydoc::Display;
use thiserror::Error;

/// wallet error
#[non_exhaustive]
#[derive(Display, Error, Debug)]
pub enum WalletError {
    /// IO error: {0}
    IOError(#[from] std::io::Error),
    /// YAML error: {0}
    YAMLError(#[from] serde_yaml::Error),
    /// Serde Sq error: {0}
    SerdeqsError(#[from] serde_qs::Error),
    /// Models error: {0}
    ModelsError(#[from] core_models::error::ModelsError),
    /// `CoreHash` error: {0}
    CoreHashError(#[from] core_hash::CoreHashError),
    /// `CoreSignature` error: {0}
    CoreSignatureError(#[from] core_signature::CoreSignatureError),
    /// Missing key error: {0}
    MissingKeyError(Address),
    /// `CoreCipher` error: {0}
    CoreCipherError(#[from] core_cipher::CipherError),
    /// Version error: {0}
    VersionError(String),
    /// Inconsistent wallet file: {0}
    InconsistentWalletFile(String),
}
