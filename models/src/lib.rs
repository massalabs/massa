//! Copyright (c) 2022 MASSA LABS <info@massa.net>
//! All the structures that are used everywhere
//!
#![warn(missing_docs)]
#![warn(unused_crate_dependencies)]

extern crate lazy_static;

// Base models shared with C-layer and P-layer (https://github.com/massalabs/massa_core)
pub use core_primitives::{
    active_block, address, amount, block_id, bytecode, clique, composite, datastore, error,
    execution, ledger, node, operation, prehash, rolls, secure_share, serialization, slot, stats,
    streaming_step, timeslots, types,
};

/// async message related structures
pub mod async_msg;
/// async message id
pub mod async_msg_id;
/// block structure
pub mod block;
/// block-related structure: block_header
pub mod block_header;
/// node configuration
pub mod config;
/// deferred call id
pub mod deferred_calls;
/// denunciation
pub mod denunciation;
/// endorsements
pub mod endorsement;
/// mapping grpc
pub mod mapping_grpc;
/// smart contract output events
pub mod output_event;
/// versions
pub mod version;

/// Test utils
#[cfg(feature = "test-exports")]
pub mod test_exports;
