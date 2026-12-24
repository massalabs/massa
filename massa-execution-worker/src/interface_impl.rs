// Copyright (c) 2022 MASSA LABS <info@massa.net>

//! Implementation of the interface between massa-execution-worker and massa-sc-runtime.
//! This allows the VM runtime to access the Massa execution context,
//! for example to interact with the ledger.
//! See the definition of Interface in the massa-sc-runtime crate for functional details.

use crate::context::ExecutionContext;

use massa_deferred_calls::DeferredCall;

use massa_execution_exports::{
    execution_info::{OriginTransferContext, TransferContext},
    ExecutionConfig, ExecutionStackElement,
};
use massa_models::async_msg::{AsyncMessage, AsyncMessageTrigger};

use massa_models::{
    address::Address, amount::Amount, bytecode::Bytecode, datastore::get_prefix_bounds,
    deferred_calls::DeferredCallId, slot::Slot, timeslots::get_block_slot_timestamp,
};
use massa_sc_runtime::{bail, Interface, InterfaceClone, InterfaceError, Result, RuntimeModule};
#[cfg(any(
    feature = "gas_calibration",
    feature = "benchmarking",
    feature = "test-exports",
    test
))]
use num::rational::Ratio;
use parking_lot::Mutex;
use rand::Rng;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::str::FromStr;
use std::sync::Arc;
use tracing::debug;
use tracing::warn;

#[cfg(any(
    feature = "gas_calibration",
    feature = "benchmarking",
    feature = "test-exports",
    test
))]
use massa_models::datastore::Datastore;

/// helper for locking the context mutex
macro_rules! context_guard {
    ($self:ident) => {
        $self.context.lock()
    };
}

/// an implementation of the Interface trait (see massa-sc-runtime crate)
#[derive(Clone)]
pub struct InterfaceImpl {
    /// execution configuration
    config: ExecutionConfig,
    /// thread-safe shared access to the execution context (see context.rs)
    context: Arc<Mutex<ExecutionContext>>,
}

impl InterfaceImpl {
    /// creates a new `InterfaceImpl`
    ///
    /// # Arguments
    /// * `config`: execution configuration
    /// * `context`: thread-safe shared access to the current execution context (see context.rs)
    pub fn new(config: ExecutionConfig, context: Arc<Mutex<ExecutionContext>>) -> InterfaceImpl {
        InterfaceImpl { config, context }
    }

    #[cfg(any(
        feature = "gas_calibration",
        feature = "benchmarking",
        feature = "test-exports",
        test
    ))]
    /// Used to create an default interface to run SC in a test environment
    pub fn new_default(
        sender_addr: Address,
        operation_datastore: Option<Datastore>,
        config: Option<ExecutionConfig>,
    ) -> InterfaceImpl {
        use massa_db_exports::{MassaDBConfig, MassaDBController};
        use massa_db_worker::MassaDB;
        use massa_final_state::test_exports::get_sample_state;
        use massa_ledger_exports::LedgerEntry;
        use massa_models::config::{MIP_STORE_STATS_BLOCK_CONSIDERED, THREAD_COUNT};
        use massa_models::types::SetUpdateOrDelete;
        use massa_module_cache::{config::ModuleCacheConfig, controller::ModuleCache};
        use massa_pos_exports::SelectorConfig;
        use massa_pos_worker::start_selector_worker;
        use massa_versioning::{
            mips::get_mip_list,
            versioning::{MipStatsConfig, MipStore},
        };
        use parking_lot::RwLock;
        use tempfile::TempDir;

        let config = config.unwrap_or_default();
        let mip_stats_config = MipStatsConfig {
            block_count_considered: MIP_STORE_STATS_BLOCK_CONSIDERED,
            warn_announced_version_ratio: Ratio::new_raw(30, 100),
        };
        let mip_store = MipStore::try_from((get_mip_list(), mip_stats_config)).unwrap();
        let (_, selector_controller) = start_selector_worker(SelectorConfig::default())
            .expect("could not start selector controller");
        let disk_ledger = TempDir::new().expect("cannot create temp directory");
        let db_config = MassaDBConfig {
            path: disk_ledger.path().to_path_buf(),
            max_history_length: 10,
            max_final_state_elements_size: 100_000,
            max_versioning_elements_size: 100_000,
            thread_count: THREAD_COUNT,
            max_ledger_backups: 10,
            enable_metrics: false,
        };

        let db = Arc::new(RwLock::new(
            Box::new(MassaDB::new(db_config)) as Box<dyn MassaDBController + 'static>
        ));
        let (final_state, _tempfile) =
            get_sample_state(config.last_start_period, selector_controller, mip_store, db).unwrap();
        let module_cache = Arc::new(RwLock::new(ModuleCache::new(ModuleCacheConfig {
            hd_cache_path: config.hd_cache_path.clone(),
            gas_costs: config.gas_costs.clone(),
            lru_cache_size: config.lru_cache_size,
            hd_cache_size: config.hd_cache_size,
            snip_amount: config.snip_amount,
            max_module_length: config.max_bytecode_size,
            condom_limits: config.condom_limits.clone(),
        })));

        // create an empty default store
        let mip_stats_config = MipStatsConfig {
            block_count_considered: MIP_STORE_STATS_BLOCK_CONSIDERED,
            warn_announced_version_ratio: Ratio::new_raw(30, 100),
        };
        let mip_store = MipStore::try_from((get_mip_list(), mip_stats_config))
            .expect("Cannot create an empty MIP store");

        let mut execution_context = ExecutionContext::new(
            config.clone(),
            final_state,
            Default::default(),
            module_cache,
            mip_store,
            massa_hash::Hash::zero(),
        );
        execution_context.stack = vec![ExecutionStackElement {
            address: sender_addr,
            coins: Amount::zero(),
            owned_addresses: vec![sender_addr],
            operation_datastore,
        }];
        execution_context.speculative_ledger.added_changes.0.insert(
            sender_addr,
            SetUpdateOrDelete::Set(LedgerEntry {
                balance: Amount::const_init(1_000_000_000, 0),
                ..Default::default()
            }),
        );
        let context = Arc::new(Mutex::new(execution_context));
        InterfaceImpl::new(config, context)
    }

    /// Shared body of `init_call` and `init_call_without_bytecode`.
    ///
    /// Returns the target bytecode when `return_bytecode` is set. Otherwise the
    /// bytecode is only checked for presence, without being fetched when its hash
    /// is already cached in the execution context. Checks, ordering and errors are
    /// the same in both cases.
    fn init_call_impl(
        &self,
        address: &str,
        raw_coins: u64,
        return_bytecode: bool,
    ) -> Result<Option<Vec<u8>>> {
        // get target address
        let to_address = Address::from_str(address).map_err(|e| e.to_string())?;

        // write-lock context
        let mut context = context_guard!(self);

        // check that the target address is a SC address and if it exists
        context
            .check_target_sc_address(to_address)
            .map_err(|e| e.to_string())?;

        // get target bytecode (a cached hash means a non-empty bytecode is present)
        let bytecode = if return_bytecode {
            match context.get_bytecode(&to_address) {
                Some(bytecode) => Some(bytecode.0),
                None => bail!("bytecode not found for address {}", to_address),
            }
        } else {
            if context.get_cached_bytecode_hash(&to_address).is_none()
                && context.get_bytecode_and_hash(&to_address).is_none()
            {
                bail!("bytecode not found for address {}", to_address);
            }
            None
        };

        // get caller address
        let from_address = match context.stack.last() {
            Some(addr) => addr.address,
            _ => bail!("failed to read call stack current address"),
        };

        // transfer coins from caller to target address
        let coins = Amount::from_raw(raw_coins);
        // note: rights are not checked here we checked that to_address is an SC address above
        // and we know that the sender is at the top of the call stack
        if let Err(err) = context.transfer_coins(
            Some(from_address),
            Some(to_address),
            coins,
            false,
            TransferContext::AbiCallCoins,
        ) {
            bail!(
                "error transferring {} coins from {} to {}: {}",
                coins,
                from_address,
                to_address,
                err
            );
        }

        // push a new call stack element on top of the current call stack
        context.stack.push(ExecutionStackElement {
            address: to_address,
            coins,
            owned_addresses: vec![to_address],
            operation_datastore: None,
        });

        // return the target bytecode
        Ok(bytecode)
    }

    // Allow certain addresses to bypass:
    // - the event size limit
    // - the user event count per operation / asc / deferred_call
    fn bypass_event_limitation(&self, call_stack: Vec<Address>) -> bool {
        // NOTE: the router addresses are smart contract SC_1 that will call a smart contract SC_2,
        // and SC_2 will generate the event.
        // This is why we do not check against the last address in the call stack, but the one before (call_stack.len() - 2)
        // These addresses are respectively the the Mainnet and Buildnet routers for Dusa
        let allowed_router_addresses = [
            Address::from_str("AS12UMSUxgpRBB6ArZDJ19arHoxNkkpdfofQGekAiAJqsuE6PEFJy").unwrap(),
            Address::from_str("AS1XqtvX3rz2RWbnqLfaYVKEjM3VS5pny9yKDdXcmJ5C1vrcLEFd").unwrap(),
        ];
        call_stack.len() > 1 && allowed_router_addresses.contains(&call_stack[call_stack.len() - 2])
    }
}

impl InterfaceClone for InterfaceImpl {
    /// allows cloning a boxed `InterfaceImpl`
    fn clone_box(&self) -> Box<dyn Interface> {
        Box::new(self.clone())
    }
}

/// One page of datastore keys. `start_key` is exclusive. Rejected when `count`
/// is outside `1..=MAX_DATASTORE_KEYS_PAGE`.
fn paginated_datastore_keys(
    context: &ExecutionContext,
    addr: &Address,
    prefix: Option<&[u8]>,
    start_key: Option<&[u8]>,
    count: u32,
) -> Result<BTreeSet<Vec<u8>>> {
    if !(1..=massa_sc_runtime::MAX_DATASTORE_KEYS_PAGE).contains(&count) {
        bail!(
            "datastore key page size must be between 1 and {}, got {}",
            massa_sc_runtime::MAX_DATASTORE_KEYS_PAGE,
            count
        );
    }
    let start_key = match start_key {
        Some(key) => std::ops::Bound::Excluded(key.to_vec()),
        None => std::ops::Bound::Unbounded,
    };
    match context
        .get_keys(
            addr,
            prefix.unwrap_or_default(),
            start_key,
            std::ops::Bound::Unbounded,
            Some(count),
        )
        .map_err(|e| e.to_string())?
    {
        Some(keys) => Ok(keys),
        None => bail!("data entry not found"),
    }
}

/// Implementation of the Interface trait providing functions for massa-sc-runtime to call
/// in order to interact with the execution context during bytecode execution.
/// See the massa-sc-runtime crate for a functional description of the trait and its methods.
/// Note that massa-sc-runtime uses basic types (`str` for addresses, `u64` for amounts...) for genericity.
impl Interface for InterfaceImpl {
    /// prints a message in the node logs at log level 3 (debug)
    fn print(&self, message: &str) -> Result<()> {
        if cfg!(test) {
            println!("SC print: {}", message);
        } else {
            debug!("SC print: {}", message);
        }
        Ok(())
    }

    /// Execution component version active at the current slot. massa-sc-runtime can gate
    /// runtime changes on it (none at the moment).
    fn get_interface_version(&self) -> Result<u32> {
        Ok(context_guard!(self).execution_component_version)
    }

    fn increment_recursion_counter(&self) -> Result<()> {
        let mut context = context_guard!(self);

        context.recursion_counter += 1;

        if context.recursion_counter > self.config.max_recursive_calls_depth {
            return Err(InterfaceError::DepthError(
                "recursion depth limit reached".to_string(),
            ));
        }

        Ok(())
    }

    fn decrement_recursion_counter(&self) -> Result<()> {
        let mut context = context_guard!(self);

        match context.recursion_counter.checked_sub(1) {
            Some(value) => context.recursion_counter = value,
            None => {
                return Err(InterfaceError::DepthError(
                    "recursion counter underflow".to_string(),
                ));
            }
        }

        Ok(())
    }

    /// Initialize the call when bytecode calls a function from another bytecode
    /// This function transfers the coins passed as parameter,
    /// prepares the current execution context by pushing a new element on the top of the call stack,
    /// and returns the target bytecode from the ledger.
    ///
    /// # Arguments
    /// * `address`: string representation of the target address on which the bytecode will be called
    /// * `raw_coins`: raw representation (without decimal factor) of the amount of coins to transfer from the caller address to the target address at the beginning of the call
    ///
    /// # Returns
    /// The target bytecode or an error
    fn init_call(&self, address: &str, raw_coins: u64) -> Result<Vec<u8>> {
        self.init_call_impl(address, raw_coins, true)
            .map(|bytecode| bytecode.unwrap_or_default())
    }

    /// Same as `init_call`, without returning the target bytecode.
    /// It is not fetched when its hash is already cached in the execution context.
    fn init_call_without_bytecode(&self, address: &str, raw_coins: u64) -> Result<()> {
        self.init_call_impl(address, raw_coins, false).map(|_| ())
    }

    /// Called to finish the call process after a bytecode calls a function from another one.
    /// This function just pops away the top element of the call stack.
    fn finish_call(&self) -> Result<()> {
        let mut context = context_guard!(self);

        if context.stack.pop().is_none() {
            bail!("call stack out of bounds")
        }

        Ok(())
    }

    /// Get the module from cache if possible, compile it if not
    ///
    /// # Returns
    /// A `massa-sc-runtime` CL compiled module & the remaining gas after loading the module
    fn get_module(&self, bytecode: &[u8], gas_limit: u64) -> Result<RuntimeModule> {
        let context = context_guard!(self);
        let condom_limits = context.get_condom_limits();

        let ret = context
            .module_cache
            .write()
            .load_module(bytecode, gas_limit, condom_limits)
            .map_err(|e| e.to_string())?;

        Ok(ret)
    }

    /// Same as `raw_get_bytecode_for` followed by `get_module`.
    ///
    /// `function_exists`, `call` and `local_call` cost a flat amount of gas whatever
    /// the target bytecode size, so when the bytecode hash is cached in the execution
    /// context and the module is in the module cache, the bytecode is neither fetched
    /// nor hashed again. Same result, errors and gas as the uncached path.
    fn get_module_for_address(&self, address: &str, gas_limit: u64) -> Result<RuntimeModule> {
        let mut context = context_guard!(self);
        let address = Address::from_str(address).map_err(|e| e.to_string())?;
        let condom_limits = context.get_condom_limits();

        if let Some((hash, bytecode_len)) = context.get_cached_bytecode_hash(&address) {
            if let Some(ret) = context.module_cache.write().load_cached_module_by_hash(
                hash,
                bytecode_len,
                gas_limit,
                condom_limits.clone(),
            ) {
                return Ok(ret.map_err(|e| e.to_string())?);
            }
        }

        let (bytecode, hash) = match context.get_bytecode_and_hash(&address) {
            Some(bytecode_and_hash) => bytecode_and_hash,
            _ => bail!("bytecode not found"),
        };
        let ret = context
            .module_cache
            .write()
            .load_module_with_hash(&bytecode.0, hash, gas_limit, condom_limits)
            .map_err(|e| e.to_string())?;

        Ok(ret)
    }

    /// Compile and return a temporary module
    ///
    /// # Returns
    /// A `massa-sc-runtime` SP compiled module & the remaining gas after loading the module
    fn get_tmp_module(&self, bytecode: &[u8], gas_limit: u64) -> Result<RuntimeModule> {
        let context = context_guard!(self);
        let condom_limits = context.get_condom_limits();

        let ret = context
            .module_cache
            .write()
            .load_tmp_module(bytecode, gas_limit, condom_limits)
            .map_err(|e| e.to_string())?;

        Ok(ret)
    }

    /// Gets the balance of the current address address (top of the stack).
    ///
    /// # Returns
    /// The raw representation (no decimal factor) of the balance of the address,
    /// or zero if the address is not found in the ledger.
    fn get_balance(&self) -> Result<u64> {
        let context = context_guard!(self);
        let address = context.get_current_address().map_err(|e| e.to_string())?;
        Ok(context.get_balance(&address).unwrap_or_default().to_raw())
    }

    /// Gets the balance of arbitrary address passed as argument.
    ///
    /// # Arguments
    /// * address: string representation of the address for which to get the balance
    ///
    /// # Returns
    /// The raw representation (no decimal factor) of the balance of the address,
    /// or zero if the address is not found in the ledger.
    fn get_balance_for(&self, address: &str) -> Result<u64> {
        let address =
            massa_models::address::Address::from_str(address).map_err(|e| e.to_string())?;
        Ok(context_guard!(self)
            .get_balance(&address)
            .unwrap_or_default()
            .to_raw())
    }

    /// Creates a new ledger entry with the initial bytecode given as argument.
    /// A new unique address is generated for that entry and returned.
    ///
    /// # Arguments
    /// * bytecode: the bytecode to set for the newly created address
    ///
    /// # Returns
    /// The string representation of the newly created address
    fn create_module(&self, bytecode: &[u8]) -> Result<String> {
        match context_guard!(self).create_new_sc_address(Bytecode(bytecode.to_vec())) {
            Ok(addr) => Ok(addr.to_string()),
            Err(err) => bail!("couldn't create new SC address: {}", err),
        }
    }

    /// Get the datastore keys (aka entries) for a given address
    ///
    /// # Returns
    /// A list of keys (keys are byte arrays)
    fn get_keys(&self, prefix_opt: Option<&[u8]>) -> Result<BTreeSet<Vec<u8>>> {
        let context = context_guard!(self);
        let addr = context.get_current_address().map_err(|e| e.to_string())?;

        // TODO update when implementing the ABI key limits
        let start_key = std::ops::Bound::Unbounded;
        // TODO update when implementing the ABI key limits
        let end_key = std::ops::Bound::Unbounded;
        // TODO update when implementing the ABI key limits
        let count = None;

        match context
            .get_keys(
                &addr,
                prefix_opt.unwrap_or_default(),
                start_key,
                end_key,
                count,
            )
            .map_err(|e| e.to_string())?
        {
            Some(value) => Ok(value),
            _ => bail!("data entry not found"),
        }
    }

    /// Get the datastore keys (aka entries) for a given address
    ///
    /// # Returns
    /// A list of keys (keys are byte arrays)
    fn get_keys_for(&self, address: &str, prefix_opt: Option<&[u8]>) -> Result<BTreeSet<Vec<u8>>> {
        let addr = &Address::from_str(address).map_err(|e| e.to_string())?;
        let context = context_guard!(self);
        // TODO update when implementing the ABI key limits
        let start_key = std::ops::Bound::Unbounded;
        // TODO update when implementing the ABI key limits
        let end_key = std::ops::Bound::Unbounded;
        // TODO update when implementing the ABI key limits
        let count = None;

        match context
            .get_keys(
                addr,
                prefix_opt.unwrap_or_default(),
                start_key,
                end_key,
                count,
            )
            .map_err(|e| e.to_string())?
        {
            Some(value) => Ok(value),
            _ => bail!("data entry not found"),
        }
    }

    /// One page of datastore keys for the current address.
    ///
    /// `start_key` is an exclusive cursor. `count` must be in
    /// `1..=MAX_DATASTORE_KEYS_PAGE`.
    fn get_keys_paginated(
        &self,
        prefix: Option<&[u8]>,
        start_key: Option<&[u8]>,
        count: u32,
    ) -> Result<BTreeSet<Vec<u8>>> {
        let context = context_guard!(self);
        let addr = context.get_current_address().map_err(|e| e.to_string())?;
        paginated_datastore_keys(&context, &addr, prefix, start_key, count)
    }

    /// One page of datastore keys for `address`. See [`Interface::get_keys_paginated`].
    fn get_keys_for_paginated(
        &self,
        address: &str,
        prefix: Option<&[u8]>,
        start_key: Option<&[u8]>,
        count: u32,
    ) -> Result<BTreeSet<Vec<u8>>> {
        let addr = Address::from_str(address).map_err(|e| e.to_string())?;
        let context = context_guard!(self);
        paginated_datastore_keys(&context, &addr, prefix, start_key, count)
    }

    /// Gets a datastore value by key for the current address (top of the call stack).
    ///
    /// # Arguments
    /// * key: string key of the datastore entry to retrieve
    ///
    /// # Returns
    /// The datastore value matching the provided key, if found, otherwise an error.
    fn raw_get_data(&self, key: &[u8]) -> Result<Vec<u8>> {
        let context = context_guard!(self);
        let addr = context.get_current_address().map_err(|e| e.to_string())?;
        match context.get_data_entry(&addr, key) {
            Some(value) => Ok(value),
            _ => bail!("data entry not found"),
        }
    }

    /// Gets a datastore value by key for a given address.
    ///
    /// # Arguments
    /// * address: string representation of the address
    /// * key: string key of the datastore entry to retrieve
    ///
    /// # Returns
    /// The datastore value matching the provided key, if found, otherwise an error.
    fn raw_get_data_for(&self, address: &str, key: &[u8]) -> Result<Vec<u8>> {
        let addr = &massa_models::address::Address::from_str(address).map_err(|e| e.to_string())?;
        let context = context_guard!(self);
        match context.get_data_entry(addr, key) {
            Some(value) => Ok(value),
            _ => bail!("data entry not found"),
        }
    }

    /// Sets a datastore entry for the current address (top of the call stack).
    /// Fails if the address does not exist.
    /// Creates the entry if does not exist.
    ///
    /// # Arguments
    /// * address: string representation of the address
    /// * key: string key of the datastore entry to set
    /// * value: new value to set
    fn raw_set_data(&self, key: &[u8], value: &[u8]) -> Result<()> {
        let mut context = context_guard!(self);
        let addr = context.get_current_address().map_err(|e| e.to_string())?;
        context
            .set_data_entry(&addr, key.to_vec(), value.to_vec())
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Sets a datastore entry for a given address.
    /// Fails if the address does not exist.
    /// Creates the entry if it does not exist.
    ///
    /// # Arguments
    /// * address: string representation of the address
    /// * key: string key of the datastore entry to set
    /// * value: new value to set
    fn raw_set_data_for(&self, address: &str, key: &[u8], value: &[u8]) -> Result<()> {
        let addr = massa_models::address::Address::from_str(address).map_err(|e| e.to_string())?;
        let mut context = context_guard!(self);
        context
            .set_data_entry(&addr, key.to_vec(), value.to_vec())
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Appends data to a datastore entry for the current address (top of the call stack).
    /// Fails if the address or entry does not exist.
    ///
    /// # Arguments
    /// * key: string key of the datastore entry
    /// * value: value to append
    fn raw_append_data(&self, key: &[u8], value: &[u8]) -> Result<()> {
        let mut context = context_guard!(self);
        let addr = context.get_current_address().map_err(|e| e.to_string())?;
        context
            .append_data_entry(&addr, key.to_vec(), value.to_vec())
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Appends a value to a datastore entry for a given address.
    /// Fails if the entry or address does not exist.
    ///
    /// # Arguments
    /// * address: string representation of the address
    /// * key: string key of the datastore entry
    /// * value: value to append
    fn raw_append_data_for(&self, address: &str, key: &[u8], value: &[u8]) -> Result<()> {
        let addr = massa_models::address::Address::from_str(address).map_err(|e| e.to_string())?;
        context_guard!(self)
            .append_data_entry(&addr, key.to_vec(), value.to_vec())
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Deletes a datastore entry by key for the current address (top of the call stack).
    /// Fails if the address or entry does not exist.
    ///
    /// # Arguments
    /// * key: string key of the datastore entry to delete
    fn raw_delete_data(&self, key: &[u8]) -> Result<()> {
        let mut context = context_guard!(self);
        let addr = context.get_current_address().map_err(|e| e.to_string())?;
        context
            .delete_data_entry(&addr, key)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Deletes a datastore entry by key for a given address.
    /// Fails if the address or entry does not exist.
    ///
    /// # Arguments
    /// * address: string representation of the address
    /// * key: string key of the datastore entry to delete
    fn raw_delete_data_for(&self, address: &str, key: &[u8]) -> Result<()> {
        let addr = &massa_models::address::Address::from_str(address).map_err(|e| e.to_string())?;
        context_guard!(self)
            .delete_data_entry(addr, key)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Checks if a datastore entry exists for the current address (top of the call stack).
    ///
    /// # Arguments
    /// * key: string key of the datastore entry to retrieve
    ///
    /// # Returns
    /// true if the address exists and has the entry matching the provided key in its datastore, otherwise false
    fn has_data(&self, key: &[u8]) -> Result<bool> {
        let context = context_guard!(self);
        let addr = context.get_current_address().map_err(|e| e.to_string())?;
        Ok(context.has_data_entry(&addr, key))
    }

    /// Checks if a datastore entry exists for a given address.
    ///
    /// # Arguments
    /// * address: string representation of the address
    /// * key: string key of the datastore entry to retrieve
    ///
    /// # Returns
    /// true if the address exists and has the entry matching the provided key in its datastore, otherwise false
    fn has_data_for(&self, address: &str, key: &[u8]) -> Result<bool> {
        let addr = massa_models::address::Address::from_str(address).map_err(|e| e.to_string())?;
        let context = context_guard!(self);
        Ok(context.has_data_entry(&addr, key))
    }

    /// Check whether or not the caller has write access in the current context
    ///
    /// # Returns
    /// true if the caller has write access
    fn caller_has_write_access(&self) -> Result<bool> {
        let context = context_guard!(self);
        let mut call_stack_iter = context.stack.iter().rev();
        let caller_owned_addresses = if let Some(last) = call_stack_iter.next() {
            if let Some(prev_to_last) = call_stack_iter.next() {
                prev_to_last.owned_addresses.clone()
            } else {
                last.owned_addresses.clone()
            }
        } else {
            bail!("empty stack");
        };
        let current_address = context.get_current_address().map_err(|e| e.to_string())?;
        Ok(caller_owned_addresses.contains(&current_address))
    }

    /// Returns bytecode of the current address
    fn raw_get_bytecode(&self) -> Result<Vec<u8>> {
        let context = context_guard!(self);
        let address = context.get_current_address().map_err(|e| e.to_string())?;
        match context.get_bytecode(&address) {
            Some(bytecode) => Ok(bytecode.0),
            _ => bail!("bytecode not found"),
        }
    }

    /// Returns bytecode of the target address
    fn raw_get_bytecode_for(&self, address: &str) -> Result<Vec<u8>> {
        let context = context_guard!(self);
        let address = Address::from_str(address).map_err(|e| e.to_string())?;
        match context.get_bytecode(&address) {
            Some(bytecode) => Ok(bytecode.0),
            _ => bail!("bytecode not found"),
        }
    }

    /// Get the operation datastore keys (aka entries).
    /// Note that the datastore is only accessible to the initial caller level.
    ///
    /// # Returns
    /// A list of keys (keys are byte arrays)
    fn get_op_keys(&self, prefix_opt: Option<&[u8]>) -> Result<Vec<Vec<u8>>> {
        let prefix: &[u8] = prefix_opt.unwrap_or_default();

        // compute prefix range
        let prefix_range = get_prefix_bounds(prefix);
        let range_ref = (prefix_range.0.as_ref(), prefix_range.1.as_ref());

        let context = context_guard!(self);
        let stack = context.stack.last().ok_or("No stack")?;
        let datastore = stack
            .operation_datastore
            .as_ref()
            .ok_or("No datastore in stack")?;
        let keys = datastore
            .range::<Vec<u8>, _>(range_ref)
            .map(|(k, _v)| k.clone())
            .collect();
        Ok(keys)
    }

    /// Checks if an operation datastore entry exists in the operation datastore.
    /// Note that the datastore is only accessible to the initial caller level.
    ///
    /// # Arguments
    /// * key: byte array key of the datastore entry to retrieve
    ///
    /// # Returns
    /// true if the entry is matching the provided key in its operation datastore, otherwise false
    fn op_entry_exists(&self, key: &[u8]) -> Result<bool> {
        let context = context_guard!(self);
        let stack = context.stack.last().ok_or("No stack")?;
        let datastore = stack
            .operation_datastore
            .as_ref()
            .ok_or("No datastore in stack")?;
        let has_key = datastore.contains_key(key);
        Ok(has_key)
    }

    /// Gets an operation datastore value by key.
    /// Note that the datastore is only accessible to the initial caller level.
    ///
    /// # Arguments
    /// * key: byte array key of the datastore entry to retrieve
    ///
    /// # Returns
    /// The operation datastore value matching the provided key, if found, otherwise an error.
    fn get_op_data(&self, key: &[u8]) -> Result<Vec<u8>> {
        let context = context_guard!(self);
        let stack = context.stack.last().ok_or("No stack")?;
        let datastore = stack
            .operation_datastore
            .as_ref()
            .ok_or("No datastore in stack")?;
        let data = datastore
            .get(key)
            .cloned()
            .ok_or(format!("Unknown key: {:?}", key))?;
        Ok(data)
    }

    /// Hashes arbitrary data
    ///
    /// # Arguments
    /// * data: data bytes to hash
    ///
    /// # Returns
    /// The hash in bytes format
    fn hash(&self, data: &[u8]) -> Result<[u8; 32]> {
        Ok(massa_hash::Hash::compute_from(data).into_bytes())
    }

    /// Converts a public key to an address
    ///
    /// # Arguments
    /// * `public_key`: string representation of the public key
    ///
    /// # Returns
    /// The string representation of the resulting address
    fn address_from_public_key(&self, public_key: &str) -> Result<String> {
        let public_key =
            massa_signature::PublicKey::from_str(public_key).map_err(|e| e.to_string())?;
        // a public key of a version that is not accepted at this slot is refused, as one of
        // an unknown version is
        if !context_guard!(self).is_keypair_version_accepted(public_key.get_version()) {
            bail!("Unknown PublicKey version: {}", public_key.get_version());
        }
        let addr = massa_models::address::Address::from_public_key(&public_key);
        Ok(addr.to_string())
    }

    fn validate_address(&self, address: &str) -> Result<bool> {
        Ok(massa_models::address::Address::from_str(address).is_ok())
    }

    /// Verifies a signature
    ///
    /// # Arguments
    /// * data: the data bytes that were signed
    /// * signature: string representation of the signature
    /// * public key: string representation of the public key to check against
    ///
    /// # Returns
    /// true if the signature verification succeeded, false otherwise
    fn signature_verify(&self, data: &[u8], signature: &str, public_key: &str) -> Result<bool> {
        let signature = match massa_signature::Signature::from_bs58_check(signature) {
            Ok(sig) => sig,
            Err(_) => return Ok(false),
        };
        let public_key = match massa_signature::PublicKey::from_str(public_key) {
            Ok(pubk) => pubk,
            Err(_) => return Ok(false),
        };
        // a signature or a public key of a version that is not accepted at this slot does not
        // verify, as one of an unknown version does not
        {
            let context = context_guard!(self);
            if !context.is_keypair_version_accepted(signature.get_version())
                || !context.is_keypair_version_accepted(public_key.get_version())
            {
                return Ok(false);
            }
        }
        let h = massa_hash::Hash::compute_from(data);
        Ok(public_key.verify_signature(&h, &signature).is_ok())
    }

    /// Verify an EVM signature
    ///
    /// Information:
    /// * Expects a SECP256K1 signature in full ETH format.
    ///   Format: (r, s, v) v will be ignored
    ///   Length: 65 bytes
    /// * Expects a public key in raw secp256k1 format.
    ///   Length: 64 bytes
    fn evm_signature_verify(
        &self,
        message_: &[u8],
        signature_: &[u8],
        public_key_: &[u8],
    ) -> Result<bool> {
        // check the signature length
        if signature_.len() != 65 {
            return Err("invalid signature length in evm_signature_verify".into());
        }

        // parse the public key
        let public_key =
            libsecp256k1::PublicKey::parse_slice(public_key_, None).map_err(|e| e.to_string())?;

        // build the message
        let prefix = format!("\x19Ethereum Signed Message:\n{}", message_.len());
        let to_hash = [prefix.as_bytes(), message_].concat();
        let full_hash = sha3::Keccak256::digest(to_hash);
        let message = libsecp256k1::Message::parse_slice(&full_hash)
            .expect("message could not be parsed from a hash slice");

        // parse the signature as being (r, s, v)
        // r is the R.x value of the signature's R point (32 bytes)
        // s is the signature proof for R.x (32 bytes)
        // v is a recovery parameter used to ease the signature verification (1 byte)
        // see test_evm_verify for an example of its usage
        let signature = libsecp256k1::Signature::parse_standard_slice(&signature_[..64])
            .map_err(|e| e.to_string())?;

        let recovery_id: u8 = libsecp256k1::RecoveryId::parse_rpc(signature_[64])
            .map_err(|e| e.to_string())?
            .into();
        // Note: parse_rpc returns p - 27 and allow for 27, 28, 29, 30
        //       restrict to only 27 & 28 (=> 0 & 1)
        if recovery_id != 0 && recovery_id != 1 {
            // Note:
            // The v value in an EVM signature serves as a recovery ID,
            // aiding in the recovery of the public key from the signature.
            // Typically, v should be either 27 or 28
            // (or sometimes 0 or 1, depending on the implementation).
            // Ensuring that v is within the expected range is crucial
            // for correctly recovering the public key.
            // the Ethereum yellow paper specifies only 27 and 28, requiring additional checks.
            return Err(
                "invalid recovery id value (v = {recovery_id}) in evm_signature_verify".into(),
            );
        }

        // Note:
        // The s value in an EVM signature should be in the lower half of the elliptic curve
        // in order to prevent malleability attacks.
        // If s is in the high-order range, it can be converted to its low-order equivalent,
        // which should be enforced during signature verification.
        if signature.s.is_high() {
            return Err(
                "High-Order s Value are prohibited in evm_get_pubkey_from_signature".into(),
            );
        }

        // verify the signature
        Ok(libsecp256k1::verify(&message, &signature, &public_key))
    }

    /// Keccak256 hash function
    fn hash_keccak256(&self, bytes: &[u8]) -> Result<[u8; 32]> {
        Ok(sha3::Keccak256::digest(bytes).into())
    }

    /// Get an EVM address from a raw secp256k1 public key (64 bytes).
    /// Address is the last 20 bytes of the hash of the public key.
    fn evm_get_address_from_pubkey(&self, public_key_: &[u8]) -> Result<Vec<u8>> {
        // parse the public key
        let public_key =
            libsecp256k1::PublicKey::parse_slice(public_key_, None).map_err(|e| e.to_string())?;
        // compute the hash of the public key
        let hash = sha3::Keccak256::digest(&public_key.serialize()[1..]);

        // ignore the first 12 bytes of the hash
        let address = hash[12..].to_vec();

        // return the address (last 20 bytes of the hash)
        Ok(address)
    }

    /// Get a raw secp256k1 public key from an EVM signature and the signed hash.
    fn evm_get_pubkey_from_signature(&self, hash_: &[u8], signature_: &[u8]) -> Result<Vec<u8>> {
        // check the signature length
        if signature_.len() != 65 {
            return Err("invalid signature length in evm_get_pubkey_from_signature".into());
        }

        // parse the message
        let message = libsecp256k1::Message::parse_slice(hash_).map_err(|e| e.to_string())?;

        // parse the signature as being (r, s, v) use only r and s
        let signature = libsecp256k1::Signature::parse_standard_slice(&signature_[..64])
            .map_err(|e| e.to_string())?;

        // Note:
        // See evm_signature_verify explanation
        if signature.s.is_high() {
            return Err(
                "High-Order s Value are prohibited in evm_get_pubkey_from_signature".into(),
            );
        }

        // parse v as a recovery id
        let recovery_id =
            libsecp256k1::RecoveryId::parse_rpc(signature_[64]).map_err(|e| e.to_string())?;

        let recovery_id_: u8 = recovery_id.into();
        if recovery_id_ != 0 && recovery_id_ != 1 {
            // Note:
            // See evm_signature_verify explanation
            return Err(
                "invalid recovery id value (v = {recovery_id_}) in evm_get_pubkey_from_signature"
                    .into(),
            );
        }

        // recover the public key
        let recovered =
            libsecp256k1::recover(&message, &signature, &recovery_id).map_err(|e| e.to_string())?;

        // return its serialized value
        Ok(recovered.serialize().to_vec())
    }

    // Return true if the address is a User address, false if it is an SC address.
    fn is_address_eoa(&self, address_: &str) -> Result<bool> {
        let address = Address::from_str(address_).map_err(|e| e.to_string())?;
        Ok(matches!(address, Address::User(..)))
    }

    /// Transfer coins from the current address (top of the call stack) towards a target address.
    ///
    /// # Arguments
    /// * `to_address`: string representation of the address to which the coins are sent
    /// * `raw_amount`: raw representation (no decimal factor) of the amount of coins to transfer
    fn transfer_coins(&self, to_address: &str, raw_amount: u64) -> Result<()> {
        let to_address = Address::from_str(to_address).map_err(|e| e.to_string())?;
        let amount = Amount::from_raw(raw_amount);
        let mut context = context_guard!(self);
        let from_address = context.get_current_address().map_err(|e| e.to_string())?;
        context
            .transfer_coins(
                Some(from_address),
                Some(to_address),
                amount,
                true,
                TransferContext::AbiTransferCoins,
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Transfer coins from a given address towards a target address.
    ///
    /// # Arguments
    /// * `from_address`: string representation of the address that is sending the coins
    /// * `to_address`: string representation of the address to which the coins are sent
    /// * `raw_amount`: raw representation (no decimal factor) of the amount of coins to transfer
    fn transfer_coins_for(
        &self,
        from_address: &str,
        to_address: &str,
        raw_amount: u64,
    ) -> Result<()> {
        let from_address = Address::from_str(from_address).map_err(|e| e.to_string())?;
        let to_address = Address::from_str(to_address).map_err(|e| e.to_string())?;
        let amount = Amount::from_raw(raw_amount);
        let mut context = context_guard!(self);
        context
            .transfer_coins(
                Some(from_address),
                Some(to_address),
                amount,
                true,
                TransferContext::AbiTransferForCoins,
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Returns the list of owned addresses (top of the call stack).
    /// Those addresses are the ones the current execution context has write access to,
    /// typically it includes the current address itself,
    /// but also the ones that were created previously by the current call to allow initializing them.
    ///
    /// # Returns
    /// A vector with the string representation of each owned address.
    /// Note that the ordering of this vector is deterministic and conserved.
    fn get_owned_addresses(&self) -> Result<Vec<String>> {
        Ok(context_guard!(self)
            .get_current_owned_addresses()
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|addr| addr.to_string())
            .collect())
    }

    /// Returns the addresses in the call stack, from the bottom to the top.
    ///
    /// # Returns
    /// A vector with the string representation of each call stack address.
    fn get_call_stack(&self) -> Result<Vec<String>> {
        Ok(context_guard!(self)
            .get_call_stack()
            .into_iter()
            .map(|addr| addr.to_string())
            .collect())
    }

    /// Gets the amount of coins that have been transferred at the beginning of the call.
    /// See the `init_call` method.
    ///
    /// # Returns
    /// The raw representation (no decimal factor) of the amount of coins
    fn get_call_coins(&self) -> Result<u64> {
        Ok(context_guard!(self)
            .get_current_call_coins()
            .map_err(|e| e.to_string())?
            .to_raw())
    }

    /// Emits an execution event to be stored.
    ///
    /// # Arguments:
    /// data: the string data that is the payload of the event
    fn generate_event(&self, data: String) -> Result<()> {
        let mut context = context_guard!(self);

        let bypass_event_limitation = self.bypass_event_limitation(context.get_call_stack());

        // Even if we bypass the event limitation, we still limit the event size to max_event_size_v0
        let max_event_size = match bypass_event_limitation {
            true => self.config.max_event_size_v0,
            false => self.config.max_event_size,
        };

        if data.len() > max_event_size {
            bail!("Event data size is too large");
        };

        let event = context.event_create(data, false);

        // Do not increment the event count if we bypass the event limitation
        if !bypass_event_limitation {
            context.user_event_count_in_current_exec =
                context.user_event_count_in_current_exec.saturating_add(1);
        }

        let event_per_op = context.user_event_count_in_current_exec as usize;

        if event_per_op > self.config.max_event_per_operation {
            bail!("Too many event for this operation");
        }

        context.event_emit(event);
        Ok(())
    }

    /// Returns the current time (millisecond UNIX timestamp)
    /// Note that in order to ensure determinism, this is actually the time of the context slot.
    fn get_time(&self) -> Result<u64> {
        let slot = context_guard!(self).slot;
        let ts = get_block_slot_timestamp(
            self.config.thread_count,
            self.config.t0,
            self.config.genesis_timestamp,
            slot,
        )
        .map_err(|e| e.to_string())?;
        Ok(ts.as_millis())
    }

    /// Returns a pseudo-random deterministic `i64` number
    ///
    /// # Warning
    /// This random number generator is unsafe:
    /// it can be both predicted and manipulated before the execution
    fn unsafe_random(&self) -> Result<i64> {
        let distr = rand::distributions::Uniform::new_inclusive(i64::MIN, i64::MAX);
        Ok(context_guard!(self).unsafe_rng.sample(distr))
    }

    /// Returns a pseudo-random deterministic `f64` number
    ///
    /// # Warning
    /// This random number generator is unsafe:
    /// it can be both predicted and manipulated before the execution
    fn unsafe_random_f64(&self) -> Result<f64> {
        let distr = rand::distributions::Uniform::new(0f64, 1f64);
        Ok(context_guard!(self).unsafe_rng.sample(distr))
    }

    /// Adds an asynchronous message to the context speculative asynchronous pool
    ///
    /// # Arguments
    /// * `target_address`: Destination address hash in format string
    /// * `target_function`: Name of the message handling function
    /// * `validity_start`: Tuple containing the period and thread of the validity start slot
    /// * `validity_end`: Tuple containing the period and thread of the validity end slot
    /// * `max_gas`: Maximum gas for the message execution.
    ///   Bounded below by `max_instance_cost`, and above by the largest budget any slot
    ///   can ever offer. `take_batch_to_execute` only schedules a message when
    ///   `max_gas + async_msg_cst_gas_cost` fits the slot's async gas budget, which never
    ///   exceeds `max_async_gas + max_gas_per_block` (see `execute_slot`). A message above
    ///   that ceiling would be permanently unschedulable.
    /// * `fee`: Fee to pay
    /// * `raw_coins`: Coins given by the sender
    /// * `data`: Message data
    fn send_message(
        &self,
        target_address: &str,
        target_function: &str,
        validity_start: (u64, u8),
        validity_end: (u64, u8),
        max_gas: u64,
        raw_fee: u64,
        raw_coins: u64,
        data: &[u8],
        filter: Option<(&str, Option<&[u8]>)>,
    ) -> Result<()> {
        if validity_start.1 >= self.config.thread_count {
            bail!("validity start thread exceeds the configuration thread count")
        }
        if validity_end.1 >= self.config.thread_count {
            bail!("validity end thread exceeds the configuration thread count")
        }

        let target_addr = Address::from_str(target_address).map_err(|e| e.to_string())?;

        // check that the target address is an SC address
        if !matches!(target_addr, Address::SC(..)) {
            bail!("target address is not a smart contract address")
        }

        // Length verifications
        if target_function.len() > self.config.max_function_length as usize {
            bail!("Function name is too large");
        }
        if data.len() > self.config.max_parameter_length as usize {
            bail!("Parameter size is too large");
        }

        let mut execution_context = context_guard!(self);
        let emission_slot = execution_context.slot;

        if max_gas < self.config.gas_costs.max_instance_cost {
            bail!("max gas is lower than the minimum instance cost")
        }
        // Reject messages that no slot could ever schedule.
        let max_schedulable_gas = self
            .config
            .max_async_gas
            .saturating_add(self.config.max_gas_per_block)
            .saturating_sub(self.config.async_msg_cst_gas_cost);
        if max_gas > max_schedulable_gas {
            bail!(
                "max gas is higher than the maximum schedulable async gas ({})",
                max_schedulable_gas
            )
        }
        if Slot::new(validity_end.0, validity_end.1) < Slot::new(validity_start.0, validity_start.1)
        {
            bail!("validity end is earlier than the validity start")
        }
        if Slot::new(validity_end.0, validity_end.1) < emission_slot {
            bail!("validity end is earlier than the current slot")
        }

        let emission_index = execution_context.created_message_index;
        let sender = execution_context
            .get_current_address()
            .map_err(|e| e.to_string())?;
        let coins = Amount::from_raw(raw_coins);
        execution_context
            .transfer_coins(
                Some(sender),
                None,
                coins,
                true,
                TransferContext::AbiSendMsgCoins,
            )
            .map_err(|e| e.to_string())?;
        let fee = Amount::from_raw(raw_fee);
        execution_context
            .transfer_coins(
                Some(sender),
                None,
                fee,
                true,
                TransferContext::AbiSendMsgFee,
            )
            .map_err(|e| e.to_string())?;
        execution_context.push_new_message(AsyncMessage::new(
            emission_slot,
            emission_index,
            sender,
            target_addr,
            target_function.to_string(),
            max_gas,
            fee,
            coins,
            Slot::new(validity_start.0, validity_start.1),
            Slot::new(validity_end.0, validity_end.1),
            data.to_vec(),
            filter
                .map(|(addr, key)| {
                    let datastore_key = key.map(|k| k.to_vec());
                    if let Some(ref k) = datastore_key {
                        if k.len() > self.config.max_datastore_key_length as usize {
                            bail!("datastore key is too long")
                        }
                    }
                    Ok::<AsyncMessageTrigger, _>(AsyncMessageTrigger {
                        address: Address::from_str(addr).map_err(|e| e.to_string())?,
                        datastore_key,
                    })
                })
                .transpose()?,
            None,
        ));
        execution_context.created_message_index += 1;
        Ok(())
    }

    // Returns the operation id that originated the current execution if there is one
    fn get_origin_operation_id(&self) -> Result<Option<String>> {
        let operation_id = context_guard!(self)
            .origin_operation_id
            .map(|op_id| op_id.to_string());
        Ok(operation_id)
    }

    /// Returns the period of the current execution slot
    fn get_current_period(&self) -> Result<u64> {
        let slot = context_guard!(self).slot;
        Ok(slot.period)
    }

    /// Returns the thread of the current execution slot
    fn get_current_thread(&self) -> Result<u8> {
        let slot = context_guard!(self).slot;
        Ok(slot.thread)
    }

    /// Sets the bytecode of the current address
    fn raw_set_bytecode(&self, bytecode: &[u8]) -> Result<()> {
        let mut execution_context = context_guard!(self);
        let address = execution_context
            .get_current_address()
            .map_err(|e| e.to_string())?;
        match execution_context.set_bytecode(&address, Bytecode(bytecode.to_vec())) {
            Ok(()) => Ok(()),
            Err(err) => bail!("couldn't set address {} bytecode: {}", address, err),
        }
    }

    /// Sets the bytecode of an arbitrary address.
    /// Fails if the address does not exist, is an user address, or if the context doesn't have write access rights on it.
    fn raw_set_bytecode_for(&self, address: &str, bytecode: &[u8]) -> Result<()> {
        let address: Address =
            massa_models::address::Address::from_str(address).map_err(|e| e.to_string())?;
        let mut execution_context = context_guard!(self);
        match execution_context.set_bytecode(&address, Bytecode(bytecode.to_vec())) {
            Ok(()) => Ok(()),
            Err(err) => bail!("couldn't set address {} bytecode: {}", address, err),
        }
    }

    /// Hashes givens byte array with sha256
    ///
    /// # Arguments
    /// * bytes: byte array to hash
    ///
    /// # Returns
    /// The byte array of the resulting hash
    fn hash_sha256(&self, bytes: &[u8]) -> Result<[u8; 32]> {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let hash = hasher.finalize().into();
        Ok(hash)
    }

    /// Get the number of fees needed to reserve space in the target slot
    ///
    /// # Arguments
    /// * target_slot: tuple containing the period and thread of the target slot
    /// * gas_limit: the gas limit for the call
    ///
    /// # Returns
    /// A tuple containing a boolean indicating if the call is possible and the amount of fees needed
    fn get_deferred_call_quote(
        &self,
        target_slot: (u64, u8),
        gas_limit: u64,
        params_size: u64,
    ) -> Result<(bool, u64)> {
        // write-lock context
        let context = context_guard!(self);
        let current_slot = context.slot;

        if target_slot.1 >= self.config.thread_count {
            bail!("target slot thread exceeds the configuration thread count")
        }

        let target_slot = Slot::new(target_slot.0, target_slot.1);

        let gas_request =
            gas_limit.saturating_add(self.config.deferred_calls_config.call_cst_gas_cost);

        match context.deferred_calls_compute_call_fee(
            target_slot,
            gas_request,
            current_slot,
            params_size,
        ) {
            Ok(fee) => Ok((true, fee.to_raw())),
            Err(_) => Ok((false, 0)),
        }
    }

    /// Register deferred call
    ///
    /// # Arguments
    /// * target_addr: string representation of the target address
    /// * target_func: string representation of the target function
    /// * target_slot: tuple containing the period and thread of the target slot
    /// * max_gas: the gas limit for the call
    /// * coins: the amount of coins to send
    /// * params: byte array of the parameters
    ///
    /// # Returns
    /// The id of the call
    fn deferred_call_register(
        &self,
        target_addr: &str,
        target_func: &str,
        target_slot: (u64, u8),
        max_gas: u64,
        params: &[u8],
        coins: u64,
    ) -> Result<String> {
        // This function spends coins + deferred_call_quote(target_slot, max_gas).unwrap() from the caller, fails if the balance is insufficient or if the quote would return None.

        if target_slot.1 >= self.config.thread_count {
            bail!("target slot thread exceeds the configuration thread count")
        }

        let target_addr = Address::from_str(target_addr).map_err(|e| e.to_string())?;

        // check that the target address is an SC address
        if !matches!(target_addr, Address::SC(..)) {
            bail!("target address is not a smart contract address")
        }

        // Length verifications
        if target_func.len() > self.config.max_function_length as usize {
            bail!("Function name is too large");
        }
        if params.len() > self.config.max_parameter_length as usize {
            bail!("Parameter size is too large");
        }

        // check fee, slot, gas
        let (available, fee_raw) =
            self.get_deferred_call_quote(target_slot, max_gas, params.len() as u64)?;
        if !available {
            bail!("The Deferred call cannot be registered. Ensure that the target slot is not before/at the current slot nor too far in the future, and that it has at least max_gas available gas.");
        }
        let fee = Amount::from_raw(fee_raw);
        let coins = Amount::from_raw(coins);

        // write-lock context
        let mut context = context_guard!(self);

        // get caller address
        let sender_address = context.get_current_address().map_err(|e| e.to_string())?;

        let operation_id = context.origin_operation_id;
        let async_message_id = context.async_msg_id;

        // make sender pay coins + fee
        // coins + cost for booking the deferred call
        context
            .transfer_coins(
                Some(sender_address),
                None,
                coins.saturating_add(fee),
                true,
                TransferContext::DeferredCallRegister(OriginTransferContext {
                    operation_id,
                    async_message_id,
                    ..Default::default()
                }),
            )
            .map_err(|e| e.to_string())?;

        let call = DeferredCall::new(
            sender_address,
            Slot::new(target_slot.0, target_slot.1),
            target_addr,
            target_func.to_string(),
            params.to_vec(),
            coins,
            max_gas,
            fee,
            false,
        );

        let call_id = context
            .deferred_call_register(call)
            .map_err(|e| e.to_string())?;
        Ok(call_id.to_string())
    }

    /// Check if an deferred call exists
    ///
    /// # Arguments
    /// * id: the id of the call
    ///
    /// # Returns
    /// true if the call exists, false otherwise
    fn deferred_call_exists(&self, id: &str) -> Result<bool> {
        // write-lock context
        let context = context_guard!(self);

        let call_id = DeferredCallId::from_str(id).map_err(|e| e.to_string())?;
        Ok(context.deferred_call_exists(&call_id))
    }

    /// Cancel a deferred call
    ///
    /// # Arguments
    /// * id: the id of the call
    fn deferred_call_cancel(&self, id: &str) -> Result<()> {
        // Reimburses coins to the sender but not the deferred call fee to avoid spam. Cancelled items are not removed from storage to avoid manipulation, just ignored when it is their turn to be executed.

        let mut context = context_guard!(self);

        // Can only be called by the creator of the deferred call.
        let caller = context.get_current_address().map_err(|e| e.to_string())?;

        let call_id = DeferredCallId::from_str(id).map_err(|e| e.to_string())?;

        context
            .deferred_call_cancel(&call_id, caller)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    fn chain_id(&self) -> Result<u64> {
        Ok(self.config.chain_id)
    }

    /// Try to get a write lock on the execution context then set the
    /// gas_used_until_the_last_subexecution field to the given `gas_remaining` value.
    ///
    /// If the context is locked, this function does nothing but log a warning.
    fn save_gas_remaining_before_subexecution(&self, gas_remaining: u64) {
        match self.context.try_lock() {
            Some(mut context) => {
                context.gas_remaining_before_subexecution = Some(gas_remaining);
            }
            None => {
                warn!("Context is locked, cannot save gas remaining before subexecution");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use massa_models::address::Address;
    use massa_signature::KeyPair;
    use massa_versioning::mips::MIP_0002_EXECUTION_VERSION;

    // An async message asking for more gas than any slot can ever schedule is rejected.
    #[test]
    fn test_send_message_max_gas_ceiling() {
        let sender_addr = Address::from_public_key(&KeyPair::generate(0).unwrap().get_public_key());
        let interface = InterfaceImpl::new_default(sender_addr, None, None);
        let target = "AS12UMSUxgpRBB6ArZDJ19arHoxNkkpdfofQGekAiAJqsuE6PEFJy";

        let config = ExecutionConfig::default();
        let ceiling = config
            .max_async_gas
            .saturating_add(config.max_gas_per_block)
            .saturating_sub(config.async_msg_cst_gas_cost);

        let send = |max_gas: u64| {
            interface.send_message(target, "receive", (0, 0), (10, 0), max_gas, 0, 0, &[], None)
        };

        // rejected, while a message exactly at the ceiling still passes
        assert!(
            send(ceiling + 1).is_err(),
            "oversized message should be rejected"
        );
        send(ceiling).expect("a message exactly at the ceiling is still schedulable");
    }

    // A smart contract can use public keys and signatures of a version only once the MIP that
    // introduces that version is active. Before, the host functions must answer as a node that
    // does not know the version: such a node cannot parse them.
    #[test]
    fn test_signature_host_functions_follow_the_accepted_key_pair_versions() {
        use massa_models::config::MIP_STORE_STATS_BLOCK_CONSIDERED;
        use massa_versioning::mips::get_mip_list;
        use massa_versioning::versioning::{MipStatsConfig, MipStore};
        use num::rational::Ratio;

        let sender_addr = Address::from_public_key(&KeyPair::generate(0).unwrap().get_public_key());
        let interface = InterfaceImpl::new_default(sender_addr, None, None);

        let data = b"some signed data";
        let hash = massa_hash::Hash::compute_from(data);
        // (public key, signature of the data, address), as the strings a contract handles
        let signed = |keypair_version: u64| {
            let keypair = KeyPair::generate(keypair_version).unwrap();
            let public_key = keypair.get_public_key();
            (
                public_key.to_string(),
                keypair.sign(&hash).unwrap().to_string(),
                Address::from_public_key(&public_key).to_string(),
            )
        };
        let (public_key_0, signature_0, address_0) = signed(0);
        let (public_key_1, signature_1, address_1) = signed(1);

        // MIP-0003 is active in the MIP list of the tests: both versions are usable
        assert!(interface
            .signature_verify(data, &signature_0, &public_key_0)
            .unwrap());
        assert!(interface
            .signature_verify(data, &signature_1, &public_key_1)
            .unwrap());
        assert_eq!(
            interface.address_from_public_key(&public_key_0).unwrap(),
            address_0
        );
        assert_eq!(
            interface.address_from_public_key(&public_key_1).unwrap(),
            address_1
        );
        // a signature never verifies under a public key of another version, or other data
        assert!(!interface
            .signature_verify(data, &signature_1, &public_key_0)
            .unwrap());
        assert!(!interface
            .signature_verify(data, &signature_0, &public_key_1)
            .unwrap());
        assert!(!interface
            .signature_verify(b"other data", &signature_1, &public_key_1)
            .unwrap());

        // a MIP store that does not have MIP-0003, as before its activation
        let [mip_0001, mip_0002, _] = get_mip_list();
        let mip_stats_config = MipStatsConfig {
            block_count_considered: MIP_STORE_STATS_BLOCK_CONSIDERED,
            warn_announced_version_ratio: Ratio::new_raw(30, 100),
        };
        interface.context.lock().address_factory.mip_store =
            MipStore::try_from(([mip_0001, mip_0002], mip_stats_config)).unwrap();

        // version 0 is unaffected
        assert!(interface
            .signature_verify(data, &signature_0, &public_key_0)
            .unwrap());
        assert_eq!(
            interface.address_from_public_key(&public_key_0).unwrap(),
            address_0
        );
        // version 1 is refused: the signature does not verify, the public key is an error
        assert!(!interface
            .signature_verify(data, &signature_1, &public_key_1)
            .unwrap());
        assert!(interface.address_from_public_key(&public_key_1).is_err());
    }

    // On-chain public key registry (see `massa_models::public_key_registry`): the datastore
    // entry that records the public key of a user address is written by the registry and by
    // nothing else, from the activation of MIP-0003.
    #[test]
    fn test_public_key_registry_entry_is_reserved_and_paid_by_the_account() {
        use massa_models::config::MIP_STORE_STATS_BLOCK_CONSIDERED;
        use massa_models::public_key_registry::PUBLIC_KEY_REGISTRY_DATASTORE_KEY;
        use massa_versioning::mips::get_mip_list;
        use massa_versioning::versioning::{MipStatsConfig, MipStore};
        use num::rational::Ratio;

        let public_key = KeyPair::generate(1).unwrap().get_public_key();
        let user_addr = Address::from_public_key(&public_key);
        let interface = InterfaceImpl::new_default(user_addr, None, None);
        let cost_per_byte = ExecutionConfig::default()
            .storage_costs_constants
            .ledger_cost_per_byte;
        let balance = || interface.context.lock().get_balance(&user_addr).unwrap();
        let registered_key = || {
            interface
                .context
                .lock()
                .get_registered_public_key(&user_addr)
        };
        let register = |reserved_coins: Amount| {
            interface
                .context
                .lock()
                .register_public_key(&user_addr, &public_key, reserved_coins)
                .unwrap()
        };

        // Before the activation of MIP-0003 there is no registry: the entry is an ordinary
        // one, that a contract running as the user can write, and it registers nothing.
        let mip_store_with_registry = interface.context.lock().address_factory.mip_store.clone();
        let [mip_0001, mip_0002, _] = get_mip_list();
        let mip_stats_config = MipStatsConfig {
            block_count_considered: MIP_STORE_STATS_BLOCK_CONSIDERED,
            warn_announced_version_ratio: Ratio::new_raw(30, 100),
        };
        interface.context.lock().address_factory.mip_store =
            MipStore::try_from(([mip_0001, mip_0002], mip_stats_config)).unwrap();
        interface
            .raw_set_data(PUBLIC_KEY_REGISTRY_DATASTORE_KEY, b"something")
            .unwrap();
        interface
            .raw_append_data(PUBLIC_KEY_REGISTRY_DATASTORE_KEY, b" else")
            .unwrap();
        assert!(!register(Amount::zero()));
        assert_eq!(registered_key(), None);

        // From the activation, no host function can write, extend or delete the entry of a
        // user address. The other entries are not concerned.
        interface.context.lock().address_factory.mip_store = mip_store_with_registry;
        let key = PUBLIC_KEY_REGISTRY_DATASTORE_KEY;
        let user = user_addr.to_string();
        assert!(interface.raw_set_data(key, &public_key.to_bytes()).is_err());
        assert!(interface.raw_append_data(key, b"!").is_err());
        assert!(interface.raw_delete_data(key).is_err());
        assert!(interface
            .raw_set_data_for(&user, key, &public_key.to_bytes())
            .is_err());
        assert!(interface.raw_append_data_for(&user, key, b"!").is_err());
        assert!(interface.raw_delete_data_for(&user, key).is_err());
        interface.raw_set_data(b"another key", b"value").unwrap();
        interface.raw_append_data(b"another key", b"!").unwrap();
        interface.raw_delete_data(b"another key").unwrap();
        assert_eq!(
            interface.raw_get_data(key).unwrap(),
            b"something else".to_vec()
        );
        // what was written before the activation is not the key of the address
        assert_eq!(registered_key(), None);

        // The key is not recorded when the account cannot pay the storage on top of the coins
        // that its operation may spend.
        let balance_before = balance();
        assert!(!register(balance_before));
        assert_eq!(balance(), balance_before);
        assert_eq!(registered_key(), None);

        // The key is recorded in place of what was there. The account pays the storage of the
        // bytes that are added: the entry and its key were already paid.
        assert!(register(Amount::zero()));
        assert_eq!(registered_key(), Some(public_key.clone()));
        assert_eq!(interface.raw_get_data(key).unwrap(), public_key.to_bytes());
        assert_eq!(
            balance_before.saturating_sub(balance()),
            cost_per_byte
                .checked_mul_u64((public_key.to_bytes().len() - b"something else".len()) as u64)
                .unwrap()
        );

        // once recorded, nothing changes any more
        let balance_before = balance();
        assert!(!register(Amount::zero()));
        assert_eq!(balance(), balance_before);
        assert!(interface.raw_delete_data(key).is_err());
        assert_eq!(registered_key(), Some(public_key.clone()));

        // A reference to the registry is of no use to a smart contract: it is not a public
        // key that the host functions accept.
        let reference = public_key.registry_reference().to_string();
        assert!(interface.address_from_public_key(&reference).is_err());
        let keypair_1 = KeyPair::generate(1).unwrap();
        let signature = keypair_1
            .sign(&massa_hash::Hash::compute_from(b"data"))
            .unwrap()
            .to_string();
        assert!(interface
            .signature_verify(b"data", &signature, &keypair_1.get_public_key().to_string())
            .unwrap());
        assert!(!interface
            .signature_verify(
                b"data",
                &signature,
                &keypair_1.get_public_key().registry_reference().to_string()
            )
            .unwrap_or(false));

        // a version 0 public key is never recorded
        let public_key_0 = KeyPair::generate(0).unwrap().get_public_key();
        let user_addr_0 = Address::from_public_key(&public_key_0);
        let interface_0 = InterfaceImpl::new_default(user_addr_0, None, None);
        assert!(!interface_0
            .context
            .lock()
            .register_public_key(&user_addr_0, &public_key_0, Amount::zero())
            .unwrap());
        assert!(!interface_0.has_data(key).unwrap());

        // the entry of that name of a smart contract address is an ordinary entry
        let sc_addr =
            Address::from_str("AS1Bc3kZ6LhPLJvXV4vcVJLFRExRFbkPWD7rCg9aAdQ1NGzRwgnu").unwrap();
        let interface_sc = InterfaceImpl::new_default(sc_addr, None, None);
        interface_sc.raw_set_data(key, b"value").unwrap();
        interface_sc.raw_append_data(key, b"!").unwrap();
        interface_sc.raw_delete_data(key).unwrap();
    }

    // The runtime can gate changes on the reported version: it must follow the execution
    // component version active at the current slot, on both sides of an activation.
    #[test]
    fn test_get_interface_version_follows_execution_component_version() {
        let sender_addr = Address::from_public_key(&KeyPair::generate(0).unwrap().get_public_key());
        let interface = InterfaceImpl::new_default(sender_addr, None, None);

        interface.context.lock().execution_component_version = MIP_0002_EXECUTION_VERSION - 1;
        assert_eq!(
            interface.get_interface_version().unwrap(),
            MIP_0002_EXECUTION_VERSION - 1
        );

        interface.context.lock().execution_component_version = MIP_0002_EXECUTION_VERSION;
        assert_eq!(
            interface.get_interface_version().unwrap(),
            MIP_0002_EXECUTION_VERSION
        );
    }

    #[test]
    fn test_get_keys() {
        let sender_addr = Address::from_public_key(&KeyPair::generate(0).unwrap().get_public_key());
        let interface = InterfaceImpl::new_default(sender_addr, None, None);

        interface.raw_set_data(b"k1", b"v1").unwrap();
        interface.raw_set_data(b"k2", b"v2").unwrap();
        interface.raw_set_data(b"l3", b"v3").unwrap();

        let keys = interface.get_keys(Some(b"k")).unwrap();

        assert_eq!(keys.len(), 2);
        assert!(keys.contains(b"k1".as_slice()));
        assert!(keys.contains(b"k2".as_slice()));
    }

    /// Pages chain without gaps or duplicates. `start_key` is exclusive.
    /// The call is rejected when `count` is out of range.
    #[test]
    fn test_get_keys_paginated_pages() {
        use massa_sc_runtime::MAX_DATASTORE_KEYS_PAGE;

        let sender_addr = Address::from_public_key(&KeyPair::generate(0).unwrap().get_public_key());
        let interface = InterfaceImpl::new_default(sender_addr, None, None);

        for i in 0..10u32 {
            let key = format!("key{i:02}");
            interface.raw_set_data(key.as_bytes(), b"v").unwrap();
        }

        assert!(interface.get_keys_paginated(None, None, 0).is_err());
        assert!(interface
            .get_keys_paginated(None, None, MAX_DATASTORE_KEYS_PAGE + 1)
            .is_err());

        let page1 = interface.get_keys_paginated(None, None, 4).unwrap();
        assert_eq!(page1.len(), 4);
        let last1 = page1.iter().next_back().unwrap().clone();
        let page2 = interface.get_keys_paginated(None, Some(&last1), 4).unwrap();
        assert_eq!(page2.len(), 4);
        assert!(page1.is_disjoint(&page2));
        let last2 = page2.iter().next_back().unwrap().clone();
        let page3 = interface.get_keys_paginated(None, Some(&last2), 4).unwrap();
        assert_eq!(page3.len(), 2);

        let mut all: Vec<Vec<u8>> = page1.into_iter().chain(page2).chain(page3).collect();
        all.sort();
        let expected: Vec<Vec<u8>> = (0..10u32)
            .map(|i| format!("key{i:02}").into_bytes())
            .collect();
        assert_eq!(all, expected);

        let one = interface
            .get_keys_for_paginated(&sender_addr.to_string(), None, None, 1)
            .unwrap();
        assert_eq!(one.len(), 1);
    }

    /// An unbounded `get_keys` that matches more than one page fails.
    #[test]
    fn test_get_keys_capped() {
        use massa_sc_runtime::MAX_DATASTORE_KEYS_PAGE;

        let sender_addr = Address::from_public_key(&KeyPair::generate(0).unwrap().get_public_key());
        let interface = InterfaceImpl::new_default(sender_addr, None, None);

        for i in 0..=MAX_DATASTORE_KEYS_PAGE {
            let key = format!("k{i:06}");
            interface.raw_set_data(key.as_bytes(), b"v").unwrap();
        }

        assert!(interface.get_keys(Some(b"")).is_err());

        let page = interface
            .get_keys_paginated(None, None, MAX_DATASTORE_KEYS_PAGE)
            .unwrap();
        assert_eq!(page.len(), MAX_DATASTORE_KEYS_PAGE as usize);
    }

    #[test]
    fn test_get_op_keys() {
        let sender_addr = Address::from_public_key(&KeyPair::generate(0).unwrap().get_public_key());

        let mut operation_datastore = Datastore::new();
        operation_datastore.insert(b"k1".to_vec(), b"v1".to_vec());
        operation_datastore.insert(b"k2".to_vec(), b"v2".to_vec());
        operation_datastore.insert(b"l3".to_vec(), b"v3".to_vec());

        let interface = InterfaceImpl::new_default(sender_addr, Some(operation_datastore), None);

        let op_keys = interface.get_op_keys(Some(b"k")).unwrap();

        assert_eq!(op_keys.len(), 2);
        assert!(op_keys.contains(&b"k1".to_vec()));
        assert!(op_keys.contains(&b"k2".to_vec()));
    }
}

#[test]
fn test_evm_verify() {
    use hex_literal::hex;

    // signature info
    let address_ = hex!("807a7bb5193edf9898b9092c1597bb966fe52514");
    let message_ = b"test";
    let signature_ = hex!("d0d05c35080635b5e865006c6c4f5b5d457ec342564d8fc67ce40edc264ccdab3f2f366b5bd1e38582538fed7fa6282148e86af97970a10cb3302896f5d68ef51b");
    let private_key_ = hex!("ed6602758bdd68dc9df67a6936ed69807a74b8cc89bdc18f3939149d02db17f3");

    // build original public key
    let private_key = libsecp256k1::SecretKey::parse_slice(&private_key_).unwrap();
    let public_key = libsecp256k1::PublicKey::from_secret_key(&private_key);

    // build the message
    let prefix = format!("\x19Ethereum Signed Message:\n{}", message_.len());
    let to_hash = [prefix.as_bytes(), message_].concat();
    let full_hash = sha3::Keccak256::digest(to_hash);
    let message = libsecp256k1::Message::parse_slice(&full_hash).unwrap();

    // parse the signature as being (r, s, v)
    // r is the R.x value of the signature's R point (32 bytes)
    // s is the signature proof for R.x (32 bytes)
    // v is a recovery parameter used to ease the signature verification (1 byte)
    let signature = libsecp256k1::Signature::parse_standard_slice(&signature_[..64]).unwrap();
    let recovery_id = libsecp256k1::RecoveryId::parse_rpc(signature_[64]).unwrap();

    // check 1
    // verify the signature
    assert!(libsecp256k1::verify(&message, &signature, &public_key));

    // check 2
    // recover the public key using v and match it with the derived one
    let recovered = libsecp256k1::recover(&message, &signature, &recovery_id).unwrap();
    assert_eq!(public_key, recovered);

    // check 3
    // sign the message and match it with the original signature
    let (second_signature, _) = libsecp256k1::sign(&message, &private_key);
    assert_eq!(signature, second_signature);

    // check 4
    // generate the address from the public key and match it with the original address
    // address is the last 20 bytes of the hash of the public key in raw format (64 bytes)
    let raw_public_key = public_key.serialize();
    let hash = sha3::Keccak256::digest(&raw_public_key[1..]).to_vec();
    let generated_address = &hash[12..];
    assert_eq!(generated_address, address_);
}

#[cfg(test)]
mod datastore_key_interface_regressions {
    use super::*;
    use crate::{active_history::ActiveHistory, speculative_ledger::SpeculativeLedger};
    use massa_execution_exports::ExecutionOutput;
    use massa_final_state::{FinalStateController, MockFinalStateController, StateChanges};
    use massa_ledger_exports::{
        LedgerChanges, LedgerEntry, LedgerEntryUpdate, MockLedgerControllerWrapper,
    };
    use massa_models::address::Address;
    use massa_models::slot::Slot;
    use massa_models::types::{SetOrDelete, SetUpdateOrDelete};
    use massa_sc_runtime::Interface;
    use parking_lot::RwLock;
    use std::collections::{BTreeMap, BTreeSet, VecDeque};
    use std::ops::Bound;
    use std::sync::Arc;

    type LedgerKeys = Arc<RwLock<BTreeMap<Address, BTreeSet<Vec<u8>>>>>;

    fn address(seed: &str) -> Address {
        Address::from_str(seed).unwrap()
    }

    fn key(prefix: &str, index: usize) -> Vec<u8> {
        format!("{prefix}{index:03}").into_bytes()
    }

    fn fixture() -> (
        InterfaceImpl,
        LedgerKeys,
        Address,
        Arc<RwLock<ActiveHistory>>,
    ) {
        let current = address("AU12cMW9zRKFDS43Z2W88VCmdQFxmHjAo54XvuVV34UzJeXRLXW9M");
        let target = address("AS12UMSUxgpRBB6ArZDJ19arHoxNkkpdfofQGekAiAJqsuE6PEFJy");
        let interface = InterfaceImpl::new_default(current, None, None);
        let keys: LedgerKeys = Arc::new(RwLock::new(BTreeMap::new()));

        let mut ledger = MockLedgerControllerWrapper::new();
        let ledger_keys = keys.clone();
        ledger.set_expectations(move |mock| {
            mock.expect_get_datastore_keys()
                .returning(move |addr, prefix, start, end, count| {
                    let keys = ledger_keys.read();
                    let keys = keys.get(addr)?;
                    Some(
                        keys.iter()
                            .filter(|key| key.starts_with(prefix))
                            .filter(|key| match &start {
                                Bound::Included(bound) => *key >= bound,
                                Bound::Excluded(bound) => *key > bound,
                                Bound::Unbounded => true,
                            })
                            .filter(|key| match &end {
                                Bound::Included(bound) => *key <= bound,
                                Bound::Excluded(bound) => *key < bound,
                                Bound::Unbounded => true,
                            })
                            .take(count.unwrap_or(u32::MAX) as usize)
                            .cloned()
                            .collect(),
                    )
                });
        });

        let final_state = Arc::new(RwLock::new(MockFinalStateController::new()));
        final_state
            .write()
            .expect_get_ledger()
            .return_const(Box::new(ledger));
        let final_state: Arc<RwLock<dyn FinalStateController>> = final_state;
        let config = interface.config.clone();
        let active_history = Arc::new(RwLock::new(ActiveHistory::default()));
        interface.context.lock().speculative_ledger = SpeculativeLedger::new(
            final_state,
            active_history.clone(),
            config.max_datastore_key_length,
            config.max_bytecode_size,
            config.max_datastore_value_size,
            config.storage_costs_constants,
            Arc::new(RwLock::new(Vec::new())),
        );
        (interface, keys, target, active_history)
    }

    fn keys(prefix: &str, count: usize) -> BTreeSet<Vec<u8>> {
        (0..count).map(|i| key(prefix, i)).collect()
    }

    fn set_address_keys(ledger: &LedgerKeys, addr: Address, prefix: &str, count: usize) {
        ledger.write().insert(addr, keys(prefix, count));
    }

    fn assert_error<T>(result: massa_sc_runtime::Result<T>, expected: &str) {
        match result {
            Err(error) => assert_eq!(
                error.to_string(),
                format!("Interface generic error {expected}")
            ),
            Ok(_) => panic!("query should be rejected: {expected}"),
        }
    }

    fn history_output(
        slot: Slot,
        addr: Address,
        change: SetUpdateOrDelete<LedgerEntry, LedgerEntryUpdate>,
    ) -> ExecutionOutput {
        let mut ledger_changes = LedgerChanges::default();
        ledger_changes.0.insert(addr, change);
        ExecutionOutput {
            slot,
            block_info: None,
            state_changes: StateChanges {
                ledger_changes,
                ..Default::default()
            },
            events: Default::default(),
            #[cfg(feature = "execution-trace")]
            slot_trace: Default::default(),
            #[cfg(feature = "dump-block")]
            storage: None,
            deferred_credits_execution: Default::default(),
            cancel_async_message_execution: Default::default(),
            auto_sell_execution: Default::default(),
            transfers_history: Default::default(),
            execution_info: None,
        }
    }

    fn update(
        entries: impl IntoIterator<Item = (Vec<u8>, SetOrDelete<Vec<u8>>)>,
    ) -> LedgerEntryUpdate {
        LedgerEntryUpdate {
            datastore: entries.into_iter().collect(),
            ..Default::default()
        }
    }

    fn current_update(interface: &InterfaceImpl, addr: Address, update: LedgerEntryUpdate) {
        interface
            .context
            .lock()
            .speculative_ledger
            .added_changes
            .0
            .insert(addr, SetUpdateOrDelete::Update(update));
    }

    fn assert_current_address_unchanged(interface: &InterfaceImpl) {
        assert_eq!(
            interface.get_keys_paginated(None, None, 500).unwrap(),
            BTreeSet::from([b"a000".to_vec(), b"a001".to_vec()])
        );
    }

    #[test]
    fn unpaginated_key_queries_reject_more_than_one_page() {
        let (interface, ledger, target, _) = fixture();
        let current = address("AU12cMW9zRKFDS43Z2W88VCmdQFxmHjAo54XvuVV34UzJeXRLXW9M");

        for count in [0, 1, 499, 500, 501] {
            let mut current_keys = keys("pA", count);
            current_keys.insert(b"qA000".to_vec());
            let mut target_keys = keys("pB", count);
            target_keys.insert(b"qB000".to_vec());
            ledger.write().insert(current, current_keys);
            ledger.write().insert(target, target_keys);

            if count <= 500 {
                assert_eq!(interface.get_keys(Some(b"pA")).unwrap(), keys("pA", count));
                assert_eq!(
                    interface
                        .get_keys_for(&target.to_string(), Some(b"pB"))
                        .unwrap(),
                    keys("pB", count)
                );
            } else {
                assert_error(
                    interface.get_keys(Some(b"pA")),
                    "Runtime error: datastore key query matched more than the maximum of 500 keys",
                );
                assert_error(
                    interface.get_keys_for(&target.to_string(), Some(b"pB")),
                    "Runtime error: datastore key query matched more than the maximum of 500 keys",
                );
            }
        }
    }

    #[test]
    fn paginated_queries_enforce_counts_and_target_address() {
        use massa_sc_runtime::MAX_DATASTORE_KEYS_PAGE;

        assert_eq!(MAX_DATASTORE_KEYS_PAGE, 500);
        let (interface, ledger, target, _) = fixture();
        let current = address("AU12cMW9zRKFDS43Z2W88VCmdQFxmHjAo54XvuVV34UzJeXRLXW9M");
        set_address_keys(&ledger, current, "a", 2);
        set_address_keys(&ledger, target, "p", 501);
        ledger
            .write()
            .get_mut(&target)
            .unwrap()
            .insert(b"q000".to_vec());

        for count in [0, 501] {
            let error = format!("datastore key page size must be between 1 and 500, got {count}");
            assert_error(
                interface.get_keys_paginated(Some(b"a"), None, count),
                &error,
            );
            assert_error(
                interface.get_keys_for_paginated(&target.to_string(), Some(b"p"), None, count),
                &error,
            );
        }
        for count in [1, 499, 500] {
            assert_eq!(
                interface
                    .get_keys_paginated(Some(b"a"), None, count)
                    .unwrap(),
                keys("a", (count as usize).min(2))
            );
            assert_eq!(
                interface
                    .get_keys_for_paginated(&target.to_string(), Some(b"p"), None, count)
                    .unwrap(),
                keys("p", count as usize)
            );
        }
        assert_eq!(
            interface.get_keys_paginated(None, None, 1).unwrap(),
            keys("a", 1)
        );
    }

    #[test]
    fn paginated_target_keys_use_exclusive_prefix_scoped_cursors() {
        let (interface, ledger, target, _) = fixture();
        let current = address("AU12cMW9zRKFDS43Z2W88VCmdQFxmHjAo54XvuVV34UzJeXRLXW9M");
        set_address_keys(&ledger, current, "a", 2);
        set_address_keys(&ledger, target, "p", 501);
        ledger
            .write()
            .get_mut(&target)
            .unwrap()
            .insert(b"q000".to_vec());

        let page1 = interface
            .get_keys_for_paginated(&target.to_string(), Some(b"p"), None, 500)
            .unwrap();
        assert_eq!(page1, keys("p", 500));
        let page2 = interface
            .get_keys_for_paginated(&target.to_string(), Some(b"p"), Some(b"p499"), 500)
            .unwrap();
        assert_eq!(page2, BTreeSet::from([b"p500".to_vec()]));
        assert!(interface
            .get_keys_for_paginated(&target.to_string(), Some(b"p"), Some(b"p500"), 500)
            .unwrap()
            .is_empty());

        for (cursor, expected) in [
            (b"o".as_slice(), Some(b"p000".to_vec())),
            (b"p010".as_slice(), Some(b"p011".to_vec())),
            (b"p010a".as_slice(), Some(b"p011".to_vec())),
            (b"q000".as_slice(), None),
        ] {
            let page = interface
                .get_keys_for_paginated(&target.to_string(), Some(b"p"), Some(cursor), 1)
                .unwrap();
            assert_eq!(page, expected.into_iter().collect::<BTreeSet<_>>());
        }

        let own = interface.get_keys_paginated(Some(b"a"), None, 2).unwrap();
        assert_eq!(own, keys("a", 2));
        assert!(own.is_disjoint(&page1));
    }

    #[test]
    fn paginated_keys_merge_history_and_current_updates() {
        let (interface, ledger, target, active_history) = fixture();
        let current = address("AU12cMW9zRKFDS43Z2W88VCmdQFxmHjAo54XvuVV34UzJeXRLXW9M");
        set_address_keys(&ledger, current, "a", 2);
        set_address_keys(&ledger, target, "p", 501);
        ledger
            .write()
            .get_mut(&target)
            .unwrap()
            .insert(b"q000".to_vec());

        let mut history = BTreeMap::new();
        history.insert(b"p001".to_vec(), SetOrDelete::Delete);
        history.insert(b"p002".to_vec(), SetOrDelete::Set(b"updated".to_vec()));
        history.insert(b"p501".to_vec(), SetOrDelete::Set(b"added".to_vec()));
        active_history.write().0 = VecDeque::from([history_output(
            Slot::new(1, 0),
            target,
            SetUpdateOrDelete::Update(update(history)),
        )]);

        let mut current_changes = BTreeMap::new();
        current_changes.insert(b"p000".to_vec(), SetOrDelete::Delete);
        current_changes.insert(b"p001".to_vec(), SetOrDelete::Set(b"restored".to_vec()));
        current_changes.insert(b"p502".to_vec(), SetOrDelete::Set(b"added".to_vec()));
        current_update(&interface, target, update(current_changes));

        let expected_first: BTreeSet<_> = (1..=500).map(|i| key("p", i)).collect();
        let first = interface
            .get_keys_for_paginated(&target.to_string(), Some(b"p"), None, 500)
            .unwrap();
        assert_eq!(first, expected_first);
        let expected_second = BTreeSet::from([b"p501".to_vec(), b"p502".to_vec()]);
        let second = interface
            .get_keys_for_paginated(&target.to_string(), Some(b"p"), Some(b"p500"), 500)
            .unwrap();
        assert_eq!(second, expected_second);
        assert!(interface
            .get_keys_for_paginated(&target.to_string(), Some(b"p"), Some(b"p502"), 500)
            .unwrap()
            .is_empty());

        let all_first = interface
            .get_keys_for_paginated(&target.to_string(), None, None, 500)
            .unwrap();
        let all_second = interface
            .get_keys_for_paginated(&target.to_string(), None, Some(b"p500"), 500)
            .unwrap();
        assert_eq!(all_first, expected_first);
        assert_eq!(
            all_second,
            BTreeSet::from([b"p501".to_vec(), b"p502".to_vec(), b"q000".to_vec()])
        );
        assert_current_address_unchanged(&interface);
    }

    #[test]
    fn paginated_keys_replace_history_sets_before_current_updates() {
        let (interface, ledger, target, active_history) = fixture();
        let current = address("AU12cMW9zRKFDS43Z2W88VCmdQFxmHjAo54XvuVV34UzJeXRLXW9M");
        set_address_keys(&ledger, current, "a", 2);
        set_address_keys(&ledger, target, "p", 501);
        ledger
            .write()
            .get_mut(&target)
            .unwrap()
            .insert(b"q000".to_vec());

        let history_set = BTreeMap::from([
            (b"p100".to_vec(), b"one".to_vec()),
            (b"p101".to_vec(), b"two".to_vec()),
            (b"q100".to_vec(), b"q".to_vec()),
        ]);
        let mut later_history = BTreeMap::new();
        later_history.insert(b"p100".to_vec(), SetOrDelete::Delete);
        later_history.insert(b"p102".to_vec(), SetOrDelete::Set(b"three".to_vec()));
        active_history.write().0 = VecDeque::from([
            history_output(
                Slot::new(1, 0),
                target,
                SetUpdateOrDelete::Set(LedgerEntry {
                    datastore: history_set,
                    ..Default::default()
                }),
            ),
            history_output(
                Slot::new(2, 0),
                target,
                SetUpdateOrDelete::Update(update(later_history)),
            ),
        ]);

        let mut current_changes = BTreeMap::new();
        current_changes.insert(b"p101".to_vec(), SetOrDelete::Delete);
        current_changes.insert(b"p100".to_vec(), SetOrDelete::Set(b"restored".to_vec()));
        current_changes.insert(b"p103".to_vec(), SetOrDelete::Set(b"four".to_vec()));
        current_update(&interface, target, update(current_changes));

        let expected = BTreeSet::from([
            b"p100".to_vec(),
            b"p102".to_vec(),
            b"p103".to_vec(),
            b"q100".to_vec(),
        ]);
        assert_eq!(
            interface
                .get_keys_for_paginated(&target.to_string(), None, None, 500)
                .unwrap(),
            expected
        );
        assert_current_address_unchanged(&interface);
    }

    #[test]
    fn paginated_keys_restore_deleted_history_with_current_set() {
        let (interface, ledger, target, active_history) = fixture();
        let current = address("AU12cMW9zRKFDS43Z2W88VCmdQFxmHjAo54XvuVV34UzJeXRLXW9M");
        set_address_keys(&ledger, current, "a", 2);
        set_address_keys(&ledger, target, "p", 501);
        ledger
            .write()
            .get_mut(&target)
            .unwrap()
            .insert(b"q000".to_vec());

        active_history.write().0 = VecDeque::from([history_output(
            Slot::new(1, 0),
            target,
            SetUpdateOrDelete::Delete,
        )]);
        assert_error(
            interface.get_keys_for_paginated(&target.to_string(), Some(b"p"), None, 10),
            "data entry not found",
        );

        let current_set = BTreeMap::from([
            (b"p700".to_vec(), b"new".to_vec()),
            (b"q700".to_vec(), b"new q".to_vec()),
        ]);
        interface
            .context
            .lock()
            .speculative_ledger
            .added_changes
            .0
            .insert(
                target,
                SetUpdateOrDelete::Set(LedgerEntry {
                    datastore: current_set,
                    ..Default::default()
                }),
            );
        let expected = BTreeSet::from([b"p700".to_vec(), b"q700".to_vec()]);
        assert_eq!(
            interface
                .get_keys_for_paginated(&target.to_string(), None, None, 10)
                .unwrap(),
            expected
        );
        assert_current_address_unchanged(&interface);
    }
}

#[cfg(test)]
mod module_for_address_regressions {
    use super::*;
    use massa_hash::Hash;
    use massa_ledger_exports::LedgerEntry;
    use massa_models::types::SetUpdateOrDelete;
    use massa_sc_runtime::Interface;
    use massa_signature::KeyPair;

    const VALID_WASM: &[u8] = include_bytes!("tests/wasm/receive_message.wasm");
    const INVALID_WASM: &[u8] = b"not a wasm module";
    const SC: &str = "AS12UMSUxgpRBB6ArZDJ19arHoxNkkpdfofQGekAiAJqsuE6PEFJy";

    fn sc() -> Address {
        Address::from_str(SC).unwrap()
    }

    fn cached_hash(interface: &InterfaceImpl) -> Option<(Hash, usize)> {
        interface.context.lock().get_cached_bytecode_hash(&sc())
    }

    /// Result of the uncached path that `get_module_for_address` replaces
    fn default_path(interface: &InterfaceImpl) -> std::result::Result<(), String> {
        let bytecode = interface
            .raw_get_bytecode_for(SC)
            .map_err(|e| e.to_string())?;
        interface
            .get_module(&bytecode, u64::MAX)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn by_address(interface: &InterfaceImpl) -> std::result::Result<(), String> {
        interface
            .get_module_for_address(SC, u64::MAX)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    // MASSA-007: while the bytecode hash of an address is cached, `get_module_for_address`
    // must still load the module of the current bytecode, so every bytecode change and
    // every snapshot reset drops the cached hash.
    #[test]
    fn test_get_module_for_address_follows_bytecode_changes() {
        let sender_addr = Address::from_public_key(&KeyPair::generate(0).unwrap().get_public_key());
        let interface = InterfaceImpl::new_default(sender_addr, None, None);
        interface
            .context
            .lock()
            .speculative_ledger
            .added_changes
            .0
            .insert(
                sc(),
                SetUpdateOrDelete::Set(LedgerEntry {
                    bytecode: Bytecode(VALID_WASM.to_vec()),
                    ..Default::default()
                }),
            );
        let valid = Some((Hash::compute_from(VALID_WASM), VALID_WASM.len()));

        // cold, then served from the cached hash
        assert_eq!(cached_hash(&interface), None);
        assert_eq!(by_address(&interface), Ok(()));
        assert_eq!(cached_hash(&interface), valid);
        assert_eq!(by_address(&interface), Ok(()));
        assert_eq!(by_address(&interface), default_path(&interface));

        // a bytecode change drops the cached hash: the new, invalid, module is loaded
        let snapshot = interface.context.lock().speculative_ledger.get_snapshot();
        interface
            .context
            .lock()
            .speculative_ledger
            .set_bytecode_raw(&sc(), Bytecode(INVALID_WASM.to_vec()));
        assert_eq!(cached_hash(&interface), None);
        let err = by_address(&interface).expect_err("the new bytecode is invalid");
        assert_eq!(Err(err), default_path(&interface));
        assert_eq!(
            cached_hash(&interface),
            Some((Hash::compute_from(INVALID_WASM), INVALID_WASM.len()))
        );
        // still invalid when served from the cached hash
        assert_eq!(by_address(&interface), default_path(&interface));
        assert!(by_address(&interface).is_err());

        // a snapshot reset reverts the bytecode and drops the cached hash
        interface
            .context
            .lock()
            .speculative_ledger
            .reset_to_snapshot(snapshot);
        assert_eq!(cached_hash(&interface), None);
        assert_eq!(by_address(&interface), Ok(()));
        assert_eq!(cached_hash(&interface), valid);

        // empty bytecode: same error as the default path, and never cached
        interface
            .context
            .lock()
            .speculative_ledger
            .set_bytecode_raw(&sc(), Bytecode(Vec::new()));
        let err = by_address(&interface).expect_err("empty bytecode");
        assert_eq!(Err(err), default_path(&interface));
        assert_eq!(cached_hash(&interface), None);
    }
}
