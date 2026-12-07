// Copyright (c) 2022 MASSA LABS <info@massa.net>

//! This module exports generic traits representing interfaces for interacting with the Execution worker

use crate::types::{
    ExecutionBlockMetadata, ExecutionQueryRequest, ExecutionQueryResponse, ReadOnlyExecutionRequest,
};

use crate::ExecutionError;
use crate::{ExecutionAddressInfo, ReadOnlyExecutionOutput};
use massa_models::address::Address;
use massa_models::amount::Amount;
use massa_models::block_id::BlockId;
use massa_models::denunciation::DenunciationIndex;
use massa_models::error::ModelsError;
use massa_models::execution::EventFilter;
use massa_models::operation::{OperationId, SecureShareOperation};
use massa_models::output_event::SCOutputEvent;
use massa_models::prehash::PreHashMap;
use massa_models::public_key_registry::{
    registered_public_key_from_datastore_value, PUBLIC_KEY_REGISTRY_DATASTORE_KEY,
};
use massa_models::slot::Slot;
use massa_models::stats::ExecutionStats;
use massa_signature::{MassaSignatureError, PublicKey};
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

#[cfg(feature = "execution-trace")]
use crate::types_trace_info::{AbiTrace, SlotAbiCallStack, Transfer};

/// Future resolving to the result of a queued read-only execution
pub type ReadOnlyExecutionFuture =
    Pin<Box<dyn Future<Output = Result<ReadOnlyExecutionOutput, ExecutionError>> + Send>>;

/// For each address, the public key recorded for it in the on-chain public key registry
/// (see `massa_models::public_key_registry`) as of the final state, if any.
///
/// Signatures are verified against the keys of the final state only: a key that is recorded
/// there stays there, and all nodes end up with the same final state.
pub fn get_final_registered_public_keys(
    execution_controller: &dyn ExecutionController,
    addresses: &[Address],
) -> Vec<Option<PublicKey>> {
    execution_controller
        .get_final_and_active_data_entry(
            addresses
                .iter()
                .map(|address| (*address, PUBLIC_KEY_REGISTRY_DATASTORE_KEY.to_vec()))
                .collect(),
        )
        .into_iter()
        .zip(addresses)
        .map(|((final_value, _active_value), address)| {
            registered_public_key_from_datastore_value(address, &final_value?)
        })
        .collect()
}

/// Verifies the signature of an operation on chain `chain_id`: against the public key of its
/// creator when the operation carries it, against the key recorded for its creator in the
/// on-chain public key registry as of the final state when the operation gives a reference to
/// it (see [`get_final_registered_public_keys`]).
pub fn verify_operation_signature(
    execution_controller: &dyn ExecutionController,
    operation: &SecureShareOperation,
    chain_id: u64,
) -> Result<(), ModelsError> {
    if !operation.content_creator_pub_key.is_registry_reference() {
        return operation.verify_signature(chain_id);
    }
    let registered_key = get_final_registered_public_keys(
        execution_controller,
        &[operation.content_creator_address],
    )
    .pop()
    .flatten()
    .ok_or_else(|| {
        ModelsError::MassaSignatureError(MassaSignatureError::SignatureError(format!(
            "the public key of {} is given by a reference to the public key registry, where no key is recorded for that address as of the final state",
            operation.content_creator_address
        )))
    })?;
    operation.verify_signature_with_registered_key(&registered_key, chain_id)
}

#[cfg_attr(feature = "test-exports", mockall::automock)]
/// interface that communicates with the execution worker thread
pub trait ExecutionController: Send + Sync {
    /// Updates blockclique status by signaling newly finalized blocks and the latest blockclique.
    ///
    /// # Arguments
    /// * `finalized_blocks`: newly finalized blocks indexed by slot.
    /// * `blockclique`: new blockclique (if changed). Indexed by slot.
    /// * `block_metadata`: storage instances and metadata for new blocks. Each storage owns refs to the block and its ops/endorsements.
    fn update_blockclique_status(
        &self,
        finalized_blocks: HashMap<Slot, BlockId>,
        new_blockclique: Option<HashMap<Slot, BlockId>>,
        block_metadata: PreHashMap<BlockId, ExecutionBlockMetadata>,
    );

    /// Atomically query the execution state with multiple requests
    fn query_state(&self, req: ExecutionQueryRequest) -> ExecutionQueryResponse;

    /// Get execution events optionally filtered by:
    /// * start slot
    /// * end slot
    /// * emitter address
    /// * original caller address
    /// * operation id
    fn get_filtered_sc_output_event(&self, filter: EventFilter) -> Vec<SCOutputEvent>;

    /// Get the final and active values of balance.
    ///
    /// # Return value
    /// * `(final_balance, active_balance)`
    fn get_final_and_candidate_balance(
        &self,
        addresses: &[Address],
    ) -> Vec<(Option<Amount>, Option<Amount>)>;

    /// Get the execution status of a batch of operations.
    ///
    ///  Return value: vector of
    ///  `(Option<speculative_status>, Option<final_status>)`
    ///  If an Option is None it means that the op execution was not found.
    ///  Note that old op executions are forgotten.
    /// Otherwise, the status is a boolean indicating whether the execution was successful (true) or if there was an error (false.)
    fn get_ops_exec_status(&self, batch: &[OperationId]) -> Vec<(Option<bool>, Option<bool>)>;

    /// Get a copy of a single datastore entry with its final and active values
    ///
    /// # Return value
    /// * `(final_data_entry, active_data_entry)`
    #[allow(clippy::type_complexity)]
    fn get_final_and_active_data_entry(
        &self,
        input: Vec<(Address, Vec<u8>)>,
    ) -> Vec<(Option<Vec<u8>>, Option<Vec<u8>>)>;

    /// Returns for a given cycle the stakers taken into account
    /// by the selector. That correspond to the `roll_counts` in `cycle - 3`.
    ///
    /// By default it returns an empty map.
    fn get_cycle_active_rolls(&self, cycle: u64) -> BTreeMap<Address, u64>;

    /// Execute read-only SC function call without causing modifications to the consensus state
    ///
    /// # arguments
    /// * `req`: an instance of `ReadOnlyCallRequest` describing the parameters of the execution
    ///
    /// # returns
    /// A future resolving to an instance of `ExecutionOutput` containing a summary of the
    /// effects of the execution, or an error if the execution failed.
    ///
    /// The request is queued (or refused) when this is called; awaiting the future
    /// only waits for the answer, without holding a thread. Dropping the future
    /// abandons the request: the execution worker skips it if it has not started it yet.
    fn execute_readonly_request_async(
        &self,
        req: ReadOnlyExecutionRequest,
    ) -> ReadOnlyExecutionFuture;

    /// Check if a denunciation has been executed given a `DenunciationIndex`
    /// (speculative, final)
    fn get_denunciation_execution_status(
        &self,
        denunciation_index: &DenunciationIndex,
    ) -> (bool, bool);

    /// Gets information about a batch of addresses.
    /// `max_keys` caps the datastore keys listed per address (`None` = unbounded);
    /// callers must pass their configured cap, never `None` on a transport path.
    fn get_addresses_infos(
        &self,
        addresses: &[Address],
        deferred_credits_max_slot: std::ops::Bound<Slot>,
        max_keys: Option<u32>,
    ) -> Vec<ExecutionAddressInfo>;

    /// Get execution statistics
    fn get_stats(&self) -> ExecutionStats;

    /// Get the current module LRU cache size
    fn get_module_lru_cache_memory_usage(&self) -> usize;

    /// Get the number of events currently in the active history
    fn get_active_history_total_event_len(&self) -> usize;

    #[cfg(feature = "execution-trace")]
    /// Get the abi call stack for a given operation id
    fn get_operation_abi_call_stack(&self, operation_id: OperationId) -> Option<Vec<AbiTrace>>;

    #[cfg(feature = "execution-trace")]
    /// Get the abi call stack for a given slot
    fn get_slot_abi_call_stack(&self, slot: Slot) -> Option<SlotAbiCallStack>;

    #[cfg(feature = "execution-trace")]
    /// Get the all transfers of MAS for a given slot
    fn get_transfers_for_slot(&self, slot: Slot) -> Option<Vec<Transfer>>;

    #[cfg(feature = "execution-trace")]
    /// Get both the ABI call stack and the direct transfers for a given slot, read from a
    /// single consistent snapshot of the execution trace history.
    ///
    /// Callers that need both datasets for a slot must use this instead of combining
    /// `get_slot_abi_call_stack` and `get_transfers_for_slot`: those are two separate reads,
    /// and a slot re-execution occurring between them can yield a response mixing data from
    /// two different executions of the same slot.
    fn get_slot_abi_call_stack_and_transfers(
        &self,
        slot: Slot,
    ) -> (Option<SlotAbiCallStack>, Option<Vec<Transfer>>);

    #[cfg(feature = "execution-trace")]
    /// Get the transfer of MAS for a given operation id
    fn get_transfer_for_op(&self, op_id: &OperationId) -> Option<Transfer>;

    /// Returns a boxed clone of self.
    /// Useful to allow cloning `Box<dyn ExecutionController>`.
    fn clone_box(&self) -> Box<dyn ExecutionController>;
}

/// Allow cloning `Box<dyn ExecutionController>`
/// Uses `ExecutionController::clone_box` internally
impl Clone for Box<dyn ExecutionController> {
    fn clone(&self) -> Box<dyn ExecutionController> {
        self.clone_box()
    }
}

/// Execution manager used to stop the execution thread
pub trait ExecutionManager {
    /// Stop the execution thread
    /// Note that we do not take self by value to consume it
    /// because it is not allowed to move out of `Box<dyn ExecutionManager>`
    /// This will improve if the `unsized_fn_params` feature stabilizes enough to be safely usable.
    fn stop(&mut self);
}
