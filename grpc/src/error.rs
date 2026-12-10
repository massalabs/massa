// Copyright (c) 2023 MASSA LABS <info@massa.net>

use std::error::Error;

use displaydoc::Display;

use core_consensus_exports::error::ConsensusError;
use core_execution_exports::ExecutionError;
use core_hash::CoreHashError;
use core_models::error::ModelsError;
use core_protocol_exports::ProtocolError;
use core_signature::CoreSignatureError;
use core_time::TimeError;
use core_versioning::versioning_factory::FactoryError;
use core_wallet::WalletError;
use tracing::error;

/// Errors of the gRPC component.
#[non_exhaustive]
#[derive(Display, thiserror::Error, Debug)]
pub enum GrpcError {
    /// `core_hash` error: {0}
    CoreHashError(#[from] CoreHashError),
    /// `core_hash` error: {0}
    CoreSignatureError(#[from] CoreSignatureError),
    /// consensus error: {0}
    ConsensusError(#[from] ConsensusError),
    /// execution error: {0}
    ExecutionError(#[from] ExecutionError),
    /// Protocol error: {0}
    ProtocolError(#[from] ProtocolError),
    /// Reflection error : {0}
    ReflectionError(#[from] tonic_reflection::server::Error),
    /// Models error: {0}
    ModelsError(#[from] ModelsError),
    /// Time error: {0}
    TimeError(#[from] TimeError),
    /// Versioning factory error: {0}
    FactoryError(#[from] FactoryError),
    /// Wallet error: {0}
    WalletError(#[from] WalletError),
    /// Internal server error: {0}
    InternalServerError(String),
    /// Invalid argument error: {0}
    InvalidArgument(String),
    /// Invalid configuration error: {0}
    ConfigError(String),
    /// Not implemented error: {0}
    Unimplemented(String),
}

impl From<GrpcError> for tonic::Status {
    fn from(error: GrpcError) -> Self {
        error!("{}", error);
        match error {
            GrpcError::CoreHashError(e) => tonic::Status::internal(e.to_string()),
            GrpcError::CoreSignatureError(e) => tonic::Status::internal(e.to_string()),
            GrpcError::ConsensusError(e) => tonic::Status::internal(e.to_string()),
            GrpcError::ExecutionError(e) => tonic::Status::internal(e.to_string()),
            GrpcError::ProtocolError(e) => tonic::Status::internal(e.to_string()),
            GrpcError::ModelsError(e) => tonic::Status::internal(e.to_string()),
            GrpcError::TimeError(e) => tonic::Status::internal(e.to_string()),
            GrpcError::FactoryError(e) => tonic::Status::internal(e.to_string()),
            GrpcError::WalletError(e) => tonic::Status::internal(e.to_string()),
            GrpcError::InternalServerError(e) => tonic::Status::internal(e),
            GrpcError::ReflectionError(e) => tonic::Status::internal(e.to_string()),
            GrpcError::InvalidArgument(e) => tonic::Status::invalid_argument(e),
            GrpcError::ConfigError(e) => tonic::Status::internal(e),
            GrpcError::Unimplemented(e) => tonic::Status::unimplemented(e),
        }
    }
}

/// returns the first IO error found
pub fn match_for_io_error(err_status: &tonic::Status) -> Option<&std::io::Error> {
    let mut err: &(dyn Error + 'static) = err_status;

    loop {
        if let Some(io_err) = err.downcast_ref::<std::io::Error>() {
            return Some(io_err);
        }

        // h2::Error do not expose std::io::Error with `source()`
        // https://github.com/hyperium/h2/pull/462
        if let Some(h2_err) = err.downcast_ref::<h2::Error>() {
            if let Some(io_err) = h2_err.get_io() {
                return Some(io_err);
            }
        }

        err = err.source()?;
    }
}
