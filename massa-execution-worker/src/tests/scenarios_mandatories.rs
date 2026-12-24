// Copyright (c) 2022 MASSA LABS <info@massa.net>

use massa_async_pool::{AsyncPool, AsyncPoolChanges, AsyncPoolConfig};
use massa_db_exports::{DBBatch, ShareableMassaDBController};
use massa_deferred_calls::config::DeferredCallsConfig;
use massa_deferred_calls::registry_changes::DeferredCallRegistryChanges;
use massa_deferred_calls::slot_changes::DeferredRegistrySlotChanges;
use massa_deferred_calls::{DeferredCall, DeferredCallRegistry};
use massa_executed_ops::{ExecutedDenunciations, ExecutedDenunciationsConfig};
use massa_execution_exports::{
    ExecutionConfig, ExecutionQueryError, ExecutionQueryRequest, ExecutionQueryRequestItem,
    ExecutionQueryResponseItem, ExecutionStackElement, ReadOnlyExecutionRequest,
    ReadOnlyExecutionTarget,
};
use massa_final_state::test_exports::get_initials;
use massa_final_state::MockFinalStateController;
use massa_hash::Hash;
use massa_ledger_exports::{LedgerEntryUpdate, MockLedgerControllerWrapper};
use massa_models::bytecode::Bytecode;
use massa_models::config::{
    CHAINID, ENDORSEMENT_COUNT, GENESIS_KEY, LEDGER_ENTRY_DATASTORE_BASE_SIZE,
    MIP_STORE_STATS_BLOCK_CONSIDERED, THREAD_COUNT,
};
use massa_models::deferred_calls::DeferredCallId;
use massa_models::prehash::PreHashMap;
use massa_models::public_key_registry::PUBLIC_KEY_REGISTRY_DATASTORE_KEY;
use massa_models::test_exports::gen_endorsements_for_denunciation;
use massa_models::types::{SetOrDelete, SetOrKeep, SetUpdateOrDelete};
use massa_models::{address::Address, amount::Amount, slot::Slot};
use massa_models::{
    async_msg::AsyncMessage,
    denunciation::Denunciation,
    execution::EventFilter,
    operation::{Operation, OperationSerializer, OperationType},
    secure_share::SecureShareContent,
};
use massa_pos_exports::{
    CycleInfo, MockSelectorControllerWrapper, PoSConfig, PoSFinalState, ProductionStats, Selection,
};
use massa_signature::KeyPair;
use massa_test_framework::{TestUniverse, WaitPoint};
use massa_versioning::mips::get_mip_list;
use massa_versioning::versioning::{MipStatsConfig, MipStore};
use mockall::predicate;
use num::rational::Ratio;
use parking_lot::RwLock;
use regex::Regex;
use std::sync::Arc;
use std::{cmp::Reverse, collections::BTreeMap, str::FromStr, time::Duration};

use super::universe::{ExecutionForeignControllers, ExecutionTestUniverse};

#[cfg(feature = "execution-trace")]
use massa_execution_exports::types_trace_info::AbiTrace;
#[cfg(feature = "execution-trace")]
use massa_execution_exports::{SCRuntimeAbiTraceType, SCRuntimeAbiTraceValue};
#[cfg(feature = "execution-trace")]
use massa_models::operation::OperationId;
#[cfg(feature = "execution-trace")]
use std::thread;

#[cfg(feature = "dump-block")]
use massa_proto_rs::massa::model::v1::FilledBlock;
#[cfg(feature = "dump-block")]
use prost::Message;
#[cfg(feature = "dump-block")]
use std::io::Cursor;

const TEST_SK_1: &str = "S18r2i8oJJyhF7Kprx98zwxAc3W4szf7RKuVMX6JydZz8zSxHeC";
const TEST_SK_2: &str = "S1FpYC4ugG9ivZZbLVrTwWtF9diSRiAwwrVX5Gx1ANSRLfouUjq";
const TEST_SK_3: &str = "S1LgXhWLEgAgCX3nm6y8PVPzpybmsYpi6yg6ZySwu5Z4ERnD7Bu";
const BLOCK_CREDIT_PART_COUNT: u64 = 3 * (1 + ENDORSEMENT_COUNT as u64);

#[allow(clippy::too_many_arguments)]
fn final_state_boilerplate(
    mock_final_state: &mut Arc<RwLock<MockFinalStateController>>,
    db: ShareableMassaDBController,
    selector_controller: &MockSelectorControllerWrapper,
    ledger_controller: &mut MockLedgerControllerWrapper,
    saved_bytecode: Option<Arc<RwLock<Option<Bytecode>>>>,
    custom_async_pool: Option<AsyncPool>,
    custom_pos_state: Option<PoSFinalState>,
    custom_deferred_call_registry: Option<DeferredCallRegistry>,
) {
    mock_final_state
        .write()
        .expect_get_slot()
        .times(1)
        .returning(move || Slot::new(0, 0));

    mock_final_state
        .write()
        .expect_get_execution_trail_hash()
        .returning(|| Hash::compute_from("Genesis".as_bytes()));

    let pos_final_state = custom_pos_state.unwrap_or_else(|| {
        let (rolls_path, _) = get_initials();
        let mut batch = DBBatch::default();
        let mut pos_final_state = PoSFinalState::new(
            PoSConfig::default(),
            "",
            &rolls_path.into_temp_path().to_path_buf(),
            Box::new(selector_controller.clone()),
            db.clone(),
        )
        .unwrap();
        pos_final_state.create_initial_cycle(&mut batch);
        db.write().write_batch(batch, Default::default(), None);
        pos_final_state
    });

    mock_final_state
        .write()
        .expect_get_pos_state()
        .return_const(pos_final_state);

    let mip_stats_config = MipStatsConfig {
        block_count_considered: MIP_STORE_STATS_BLOCK_CONSIDERED,
        warn_announced_version_ratio: Ratio::new_raw(30, 100),
    };
    let mip_list = get_mip_list();
    let mip_store =
        MipStore::try_from((mip_list, mip_stats_config)).expect("mip store creation failed");

    mock_final_state
        .write()
        .expect_get_mip_store()
        .return_const(mip_store);

    let async_pool =
        custom_async_pool.unwrap_or(AsyncPool::new(AsyncPoolConfig::default(), db.clone()));
    mock_final_state
        .write()
        .expect_get_async_pool()
        .return_const(async_pool);

    ledger_controller.set_expectations(|ledger_controller| {
        ledger_controller
            .expect_get_balance()
            .returning(move |_| Some(Amount::from_str("100").unwrap()));
        if let Some(saved_bytecode) = saved_bytecode {
            ledger_controller
                .expect_get_bytecode()
                .returning(move |_| saved_bytecode.read().clone());
        }
        ledger_controller
            .expect_entry_exists()
            .returning(move |_| false);
    });
    mock_final_state
        .write()
        .expect_get_ledger()
        .return_const(Box::new(ledger_controller.clone()));
    mock_final_state
        .write()
        .expect_executed_ops_contains()
        .return_const(false);
    mock_final_state
        .write()
        .expect_get_executed_denunciations()
        .return_const(ExecutedDenunciations::new(
            ExecutedDenunciationsConfig {
                denunciation_expire_periods: 10,
                thread_count: THREAD_COUNT,
                endorsement_count: ENDORSEMENT_COUNT,
                keep_executed_history_extra_periods: 10,
            },
            db.clone(),
        ));

    let deferred_call_registry = custom_deferred_call_registry
        .unwrap_or_else(|| DeferredCallRegistry::new(db.clone(), DeferredCallsConfig::default()));

    mock_final_state
        .write()
        .expect_get_deferred_call_registry()
        .return_const(deferred_call_registry);
}

fn expect_finalize_deploy_and_call_blocks(
    deploy_sc_slot: Slot,
    call_sc_slot: Option<Slot>,
    finalized_waitpoint_trigger_handle: WaitPoint,
    mock_final_state: &mut Arc<RwLock<MockFinalStateController>>,
) -> Arc<RwLock<Option<Bytecode>>> {
    let saved_bytecode = Arc::new(RwLock::new(None));
    let saved_bytecode_edit = saved_bytecode.clone();
    let finalized_waitpoint_trigger_handle_2 =
        finalized_waitpoint_trigger_handle.get_trigger_handle();
    mock_final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(deploy_sc_slot),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            let mut saved_bytecode = saved_bytecode_edit.write();
            if !changes.ledger_changes.get_bytecode_updates().is_empty() {
                *saved_bytecode = Some(changes.ledger_changes.get_bytecode_updates()[0].clone());
            }
            finalized_waitpoint_trigger_handle.trigger();
        });
    if let Some(call_sc_slot) = call_sc_slot {
        mock_final_state
            .write()
            .expect_finalize()
            .times(1)
            .with(
                predicate::eq(call_sc_slot),
                predicate::always(),
                predicate::always(),
            )
            .returning(move |_, _, _| {
                finalized_waitpoint_trigger_handle_2.trigger();
            });
    }
    saved_bytecode
}

fn selector_boilerplate(mock_selector: &mut MockSelectorControllerWrapper) {
    mock_selector.set_expectations(|selector_controller| {
        selector_controller
            .expect_feed_cycle()
            .returning(move |_, _, _| Ok(()));
        selector_controller
            .expect_wait_for_draws()
            .returning(move |cycle| Ok(cycle + 1));
        selector_controller
            .expect_get_producer()
            .returning(move |_| {
                Ok(Address::from_public_key(
                    &KeyPair::from_str(TEST_SK_1).unwrap().get_public_key(),
                ))
            });
    });
}

#[test]
fn test_execution_shutdown() {
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    ExecutionTestUniverse::new(foreign_controllers, ExecutionConfig::default());
}

#[test]
fn test_sending_command() {
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    let universe = ExecutionTestUniverse::new(foreign_controllers, ExecutionConfig::default());
    universe.module_controller.update_blockclique_status(
        Default::default(),
        Default::default(),
        Default::default(),
    );
}

/// Universe whose worker answers every read-only request with a queue timeout:
/// with `readonly_queue_timeout = 0`, any request expires before its execution starts.
fn universe_with_zero_readonly_queue_timeout() -> ExecutionTestUniverse {
    let exec_cfg = ExecutionConfig {
        readonly_queue_timeout: massa_time::MassaTime::from_millis(0),
        ..ExecutionConfig::default()
    };
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    ExecutionTestUniverse::new(foreign_controllers, exec_cfg)
}

fn empty_readonly_request() -> ReadOnlyExecutionRequest {
    ReadOnlyExecutionRequest {
        max_gas: 1_000_000,
        call_stack: vec![],
        target: ReadOnlyExecutionTarget::BytecodeExecution(vec![]),
        coins: None,
        fee: None,
    }
}

fn assert_readonly_queue_timeout(
    result: Result<
        massa_execution_exports::ReadOnlyExecutionOutput,
        massa_execution_exports::ExecutionError,
    >,
) {
    match result {
        Err(err @ massa_execution_exports::ExecutionError::ChannelError(_)) => {
            // the reason must survive `Display`: that is what the API returns to clients
            let displayed = err.to_string();
            assert!(
                displayed.contains("readonly request timed out"),
                "unexpected error: {displayed}"
            )
        }
        other => panic!(
            "expected a queue timeout error, got {:?}",
            other.map(|o| o.gas_cost)
        ),
    }
}

/// Runs a read-only request through the real execution worker and waits for its answer,
/// the way the API handlers do but from a synchronous test.
fn execute_readonly_blocking(
    controller: &dyn massa_execution_exports::ExecutionController,
    req: ReadOnlyExecutionRequest,
) -> Result<massa_execution_exports::ReadOnlyExecutionOutput, massa_execution_exports::ExecutionError>
{
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("tokio runtime")
        .block_on(controller.execute_readonly_request_async(req))
}

/// MASSA-011: a read-only request that waited longer than `readonly_queue_timeout`
/// is answered with a timeout error by the worker instead of being executed,
/// while the caller only awaits, without blocking a runtime thread.
#[test]
fn test_readonly_request_async_times_out_in_queue() {
    let universe = universe_with_zero_readonly_queue_timeout();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("tokio runtime");
    // the request is queued when the future is created, before it is awaited
    let future = universe
        .module_controller
        .execute_readonly_request_async(empty_readonly_request());
    assert_readonly_queue_timeout(runtime.block_on(future));
}

#[test]
fn test_readonly_execution() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller.expect_get_bytecode().returning(move |_| {
                Some(Bytecode(
                    include_bytes!("./wasm/get_call_coins_test.wasm").to_vec(),
                ))
            });
        });

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |_| Some(Amount::from_str("100").unwrap()));
            ledger_controller
                .expect_entry_exists()
                .times(1)
                .returning(move |_| true);
        });
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    let universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    let addr = Address::from_str("AU1LQrXPJ3DVL8SFRqACk31E9MVxBcmCATFiRdpEmgztGxWAx48D").unwrap();

    let mut res = execute_readonly_blocking(
        &*universe.module_controller,
        ReadOnlyExecutionRequest {
            max_gas: 100_000_000,
            call_stack: vec![ExecutionStackElement {
                address: addr,
                coins: Amount::zero(),
                owned_addresses: vec![],
                operation_datastore: None,
            }],
            target: ReadOnlyExecutionTarget::BytecodeExecution(
                include_bytes!("./wasm/event_test.wasm").to_vec(),
            ),
            coins: None,
            fee: Some(Amount::from_str("40").unwrap()),
        },
    )
    .expect("readonly execution failed");

    assert!(res.gas_cost > 0);
    assert_eq!(res.out.events.take().len(), 1, "wrong number of events");
    assert_eq!(
        res.out.state_changes.ledger_changes.0.get(&addr).unwrap(),
        &SetUpdateOrDelete::Update(LedgerEntryUpdate {
            balance: massa_models::types::SetOrKeep::Set(Amount::from_str("60").unwrap()),
            bytecode: massa_models::types::SetOrKeep::Keep,
            datastore: BTreeMap::new()
        })
    );

    let mut res2 = execute_readonly_blocking(
        &*universe.module_controller,
        ReadOnlyExecutionRequest {
            max_gas: 414_000_000, // 314_000_000 (SP COMPIL) + 100_000_000 (FOR EXECUTION)
            call_stack: vec![
                ExecutionStackElement {
                    address: addr,
                    coins: Amount::zero(),
                    owned_addresses: vec![],
                    operation_datastore: None,
                },
                ExecutionStackElement {
                    address: Address::from_str(
                        "AU1DHJY6zd6oKJPos8gQ6KYqmsTR669wes4ZhttLD9gE7PYUF3Rs",
                    )
                    .unwrap(),
                    coins: Amount::zero(),
                    owned_addresses: vec![],
                    operation_datastore: None,
                },
            ],
            target: ReadOnlyExecutionTarget::FunctionCall {
                target_addr: Address::from_str(
                    "AS12mzL2UWroPV7zzHpwHnnF74op9Gtw7H55fAmXMnCuVZTFSjZCA",
                )
                .unwrap(),
                target_func: "test".to_string(),
                parameter: vec![],
            },
            coins: Some(Amount::from_str("20").unwrap()),
            fee: Some(Amount::from_str("30").unwrap()),
        },
    )
    .expect("readonly execution failed");

    //assert_eq!(res2.out.slot, Slot::new(0, 1));
    assert!(res2.gas_cost > 0);
    assert_eq!(res2.out.events.take().len(), 1, "wrong number of events");
    assert_eq!(
        res2.out.state_changes.ledger_changes.0.get(&addr).unwrap(),
        &SetUpdateOrDelete::Update(LedgerEntryUpdate {
            balance: massa_models::types::SetOrKeep::Set(Amount::from_str("50").unwrap()),
            bytecode: massa_models::types::SetOrKeep::Keep,
            datastore: BTreeMap::new()
        })
    );
}

/// Regression test for finding F39 (read-only shared module-cache pollution).
///
/// A read-only execution can still reach bytecode-writing paths (e.g.
/// `create_new_sc_address`), and `settle_slot` used to unconditionally compile and import all
/// speculative bytecode updates into the shared RAM + on-disk module cache. Because read-only
/// state is never finalized, this let a read-only request persist junk compiled modules into
/// the global cache. This test asserts that a read-only settle imports nothing, while a normal
/// (non read-only) settle still warms the cache with the written bytecode.
#[test]
fn test_readonly_settle_does_not_pollute_module_cache() {
    use crate::active_history::ActiveHistory;
    use crate::context::ExecutionContext;
    use massa_final_state::FinalStateController;
    use massa_module_cache::config::ModuleCacheConfig;
    use massa_module_cache::controller::ModuleCache;

    // Build a context in the requested mode, simulate a bytecode write, settle the slot the
    // way the read-only / execution paths do, and return the resulting number of modules in
    // the shared LRU module cache.
    let run = |read_only: bool| -> usize {
        let exec_cfg = ExecutionConfig::default();
        let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
        final_state_boilerplate(
            &mut foreign_controllers.final_state,
            foreign_controllers.db.clone(),
            &foreign_controllers.selector_controller,
            &mut foreign_controllers.ledger_controller,
            None,
            None,
            None,
            None,
        );
        // `final_state_boilerplate` registers a `get_slot` expectation of exactly one call.
        // The direct settle path exercised below never reads it, so satisfy it explicitly.
        let _ = foreign_controllers.final_state.read().get_slot();
        let final_state: Arc<RwLock<dyn FinalStateController>> =
            foreign_controllers.final_state.clone();
        let active_history: Arc<RwLock<ActiveHistory>> = Default::default();

        // A shared module cache we own so we can inspect it after settling.
        let module_cache = Arc::new(RwLock::new(ModuleCache::new(ModuleCacheConfig {
            hd_cache_path: exec_cfg.hd_cache_path.clone(),
            gas_costs: exec_cfg.gas_costs.clone(),
            lru_cache_size: exec_cfg.lru_cache_size,
            hd_cache_size: exec_cfg.hd_cache_size,
            snip_amount: exec_cfg.snip_amount,
            max_module_length: exec_cfg.max_bytecode_size,
            condom_limits: exec_cfg.condom_limits.clone(),
        })));

        let mip_stats_config = MipStatsConfig {
            block_count_considered: MIP_STORE_STATS_BLOCK_CONSIDERED,
            warn_announced_version_ratio: Ratio::new_raw(30, 100),
        };
        let mip_store =
            MipStore::try_from((get_mip_list(), mip_stats_config)).expect("mip store creation");

        // The current call must own an address so `create_new_sc_address` has a creator.
        let owner =
            Address::from_str("AS12mzL2UWroPV7zzHpwHnnF74op9Gtw7H55fAmXMnCuVZTFSjZCA").unwrap();
        let call_stack = vec![ExecutionStackElement {
            address: owner,
            coins: Amount::zero(),
            owned_addresses: vec![owner],
            operation_datastore: None,
        }];

        let mut context = if read_only {
            ExecutionContext::readonly(
                exec_cfg.clone(),
                Slot::new(1, 0),
                call_stack,
                final_state,
                active_history,
                module_cache.clone(),
                mip_store,
            )
        } else {
            let mut context = ExecutionContext::new(
                exec_cfg.clone(),
                final_state,
                active_history,
                module_cache.clone(),
                mip_store,
                Hash::compute_from("Genesis".as_bytes()),
            );
            context.stack = call_stack;
            context.slot = Slot::new(1, 0);
            context
        };

        // Simulate the speculative bytecode write that a bytecode-writing path (e.g.
        // `create_new_sc_address` / `set_bytecode`) would produce during execution.
        context
            .speculative_ledger
            .added_changes
            .set_bytecode(owner, Bytecode(b"\x00asm\x01\x00\x00\x00".to_vec()));

        // Finalize the slot exactly like execute_readonly_request / real execution do.
        let _ = context.settle_slot(None);

        let len = module_cache.read().lru_cache_len();
        len
    };

    let readonly_cache_len = run(true);
    let real_cache_len = run(false);

    assert_eq!(
        readonly_cache_len, 0,
        "read-only settle must not import speculative bytecode into the shared module cache"
    );
    assert!(
        real_cache_len > readonly_cache_len,
        "a normal (non read-only) settle should still warm the module cache (got {} vs {})",
        real_cache_len,
        readonly_cache_len
    );
}

mod readonly_context_cleanup {
    use super::*;
    use crate::execution::ExecutionState;
    use massa_execution_exports::{ExecutionChannels, ExecutionError, ReadOnlyExecutionOutput};
    use massa_metrics::MassaMetrics;
    use massa_wallet::test_exports::create_test_wallet;

    const CANCEL_WASM: &[u8] = include_bytes!("./wasm/readonly_deferred_call_cancel.wasm");
    const OWNER_A: &str = "AS12mzL2UWroPV7zzHpwHnnF74op9Gtw7H55fAmXMnCuVZTFSjZCA";
    const OWNER_B: &str = "AS12DSPbsNvvdP1ScCivmKpbQfcJJ3tCQFkNb8ewkRuNjsgoL2AeQ";

    struct Fixture {
        state: ExecutionState,
        call_id: DeferredCallId,
        original_call: DeferredCall,
    }

    fn fixture() -> Fixture {
        let mut foreign = ExecutionForeignControllers::new_with_mocks();
        selector_boilerplate(&mut foreign.selector_controller);
        let config = ExecutionConfig::default();

        let owner_a = Address::from_str(OWNER_A).unwrap();
        let owner_b = Address::from_str(OWNER_B).unwrap();
        let target_slot = Slot::new(3, 0);
        let call_id = DeferredCallId::new(0, target_slot, 0, b"readonly-cleanup").unwrap();
        let original_call = DeferredCall::new(
            owner_a,
            target_slot,
            owner_b,
            "receive".to_string(),
            vec![1, 2, 3],
            Amount::from_str("7").unwrap(),
            100_000,
            Amount::from_raw(1),
            false,
        );

        let registry =
            DeferredCallRegistry::new(foreign.db.clone(), DeferredCallsConfig::default());
        let mut registry_changes = DeferredCallRegistryChanges::default();
        registry_changes.set_call(call_id.clone(), original_call.clone());
        registry_changes.set_effective_slot_gas(target_slot, 100_000);
        registry_changes.set_effective_total_gas(100_000);
        let mut batch = DBBatch::default();
        registry.apply_changes_to_batch(registry_changes, &mut batch);
        foreign
            .db
            .write()
            .write_batch(batch, DBBatch::default(), Some(Slot::new(1, 0)));

        let bytecode = Arc::new(RwLock::new(Some(Bytecode(CANCEL_WASM.to_vec()))));
        foreign
            .ledger_controller
            .set_expectations(|ledger_controller| {
                ledger_controller
                    .expect_entry_exists()
                    .withf(move |address| *address == owner_a || *address == owner_b)
                    .returning(|_| true);
            });
        final_state_boilerplate(
            &mut foreign.final_state,
            foreign.db.clone(),
            &foreign.selector_controller,
            &mut foreign.ledger_controller,
            Some(bytecode),
            None,
            None,
            Some(registry),
        );

        let mip_store = MipStore::try_from((
            get_mip_list(),
            MipStatsConfig {
                block_count_considered: MIP_STORE_STATS_BLOCK_CONSIDERED,
                warn_announced_version_ratio: Ratio::new_raw(30, 100),
            },
        ))
        .unwrap();
        let (slot_tx, _) = tokio::sync::broadcast::channel(1);
        #[cfg(feature = "execution-trace")]
        let (trace_tx, _) = tokio::sync::broadcast::channel(1);
        #[cfg(feature = "execution-info")]
        let (info_tx, _) = tokio::sync::broadcast::channel(1);
        let channels = ExecutionChannels {
            slot_execution_output_sender: slot_tx,
            #[cfg(feature = "execution-trace")]
            slot_execution_traces_sender: trace_tx,
            #[cfg(feature = "execution-info")]
            slot_execution_info_sender: info_tx,
        };
        let wallet = Arc::new(RwLock::new(create_test_wallet(Some(PreHashMap::default()))));
        let metrics = MassaMetrics::new(
            false,
            "0.0.0.0:9898".parse().unwrap(),
            32,
            Duration::from_secs(5),
        )
        .0;
        #[cfg(feature = "dump-block")]
        let block_storage_backend: Arc<RwLock<dyn crate::storage_backend::StorageBackend>> =
            Arc::new(RwLock::new(
                crate::storage_backend::RocksDBStorageBackend::new(
                    config.block_dump_folder_path.clone(),
                    10,
                ),
            ));
        let state = ExecutionState::new(
            config,
            foreign.final_state,
            mip_store,
            foreign.selector_controller,
            channels,
            wallet,
            metrics,
            foreign.event_cache_controller,
            #[cfg(feature = "dump-block")]
            block_storage_backend,
        );

        assert_eq!(
            state.deferred_call_info(&call_id),
            Some(original_call.clone())
        );
        Fixture {
            state,
            call_id,
            original_call,
        }
    }

    fn request(owner: &str, function: &str, id: &DeferredCallId) -> ReadOnlyExecutionRequest {
        let owner = Address::from_str(owner).unwrap();
        ReadOnlyExecutionRequest {
            max_gas: 100_000_000,
            call_stack: vec![ExecutionStackElement {
                address: owner,
                coins: Amount::zero(),
                owned_addresses: vec![owner],
                operation_datastore: None,
            }],
            target: ReadOnlyExecutionTarget::FunctionCall {
                target_addr: owner,
                target_func: function.to_string(),
                parameter: id
                    .to_string()
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect(),
            },
            coins: None,
            fee: None,
        }
    }

    fn assert_deferred_cancel_error(
        result: Result<ReadOnlyExecutionOutput, ExecutionError>,
        msg: &str,
    ) {
        let err = result.expect_err("invalid deferred call cancellation unexpectedly succeeded");
        assert!(
            matches!(&err, ExecutionError::VMError { context, error }
                if context.contains("FunctionCall") && error.to_string().contains(msg)),
            "unexpected ABI error: {err:?}"
        );
    }

    #[test]
    fn success_cancels_and_refunds() {
        let fixture = fixture();
        let owner = Address::from_str(OWNER_A).unwrap();
        let out = fixture
            .state
            .execute_readonly_request(request(OWNER_A, "cancel", &fixture.call_id))
            .expect("read-only cancellation should succeed")
            .out;

        let change = out
            .state_changes
            .deferred_call_changes
            .get_call_change(&fixture.original_call.target_slot, &fixture.call_id)
            .expect("cancellation must be present in speculative output");
        assert!(matches!(change, SetOrDelete::Set(call) if call.cancelled));
        assert!(matches!(
            out.state_changes.ledger_changes.0.get(&owner),
            Some(SetUpdateOrDelete::Update(update))
                if update.balance == SetOrKeep::Set(Amount::from_str("107").unwrap())
        ));
        assert_eq!(
            fixture.state.deferred_call_info(&fixture.call_id),
            Some(fixture.original_call)
        );
    }

    #[test]
    fn error_after_cancel_isolated() {
        let fixture = fixture();
        let result = fixture.state.execute_readonly_request(request(
            OWNER_A,
            "cancel_then_trap",
            &fixture.call_id,
        ));
        let err = result.expect_err("fixture must trap after cancellation");
        assert!(
            matches!(&err, ExecutionError::VMError { context, error }
                if context.contains("FunctionCall") && format!("{error:?}").to_lowercase().contains("unreachable")),
            "expected VM unreachable trap, got {err:?}"
        );

        // This independent read must immediately observe the clean final view.
        assert_eq!(
            fixture.state.deferred_call_info(&fixture.call_id),
            Some(fixture.original_call)
        );
    }

    #[test]
    fn other_owner_cannot_cancel() {
        let fixture = fixture();
        let result =
            fixture
                .state
                .execute_readonly_request(request(OWNER_B, "cancel", &fixture.call_id));
        assert_deferred_cancel_error(result, "only the caller");
        assert_eq!(
            fixture.state.deferred_call_info(&fixture.call_id),
            Some(fixture.original_call)
        );
    }

    #[test]
    fn absent_id_is_rejected() {
        let fixture = fixture();
        let absent_id = DeferredCallId::new(0, Slot::new(3, 0), 1, b"readonly-cleanup").unwrap();
        let result = fixture
            .state
            .execute_readonly_request(request(OWNER_A, "cancel", &absent_id));
        assert_deferred_cancel_error(result, "does not exist");
        assert_eq!(
            fixture.state.deferred_call_info(&fixture.call_id),
            Some(fixture.original_call)
        );
    }
}

/// Test the gas usage in nested calls using call SC operation
///
/// Create a smart contract and send it in the blockclique.
/// This smart contract have his sources in the sources folder.
/// It calls the test function that have a sub-call to the receive function and send it to the blockclique.
/// We are checking that the gas is going down through the execution even in sub-calls.
///
/// This test can fail if the gas is going up in the execution
#[test]
fn test_nested_call_gas_usage() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |_| Some(Amount::from_str("100").unwrap()));

            ledger_controller
                .expect_entry_exists()
                .times(2)
                .returning(move |_| false);

            ledger_controller
                .expect_entry_exists()
                .times(1)
                .returning(move |_| true);
        });
    let saved_bytecode = expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        Some(Slot::new(1, 1)),
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/nested_call.wasm"),
        include_bytes!("./wasm/test.wasm"),
    );
    finalized_waitpoint.wait();
    let address = universe.get_address_sc_deployed(Slot::new(1, 0));

    // Call the function test of the smart contract
    let operation = ExecutionTestUniverse::create_call_sc_operation(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        10000000,
        Amount::from_str("0").unwrap(),
        Amount::from_str("0").unwrap(),
        Address::from_str(&address).unwrap(),
        String::from("test"),
        address.as_bytes().to_vec(),
    )
    .unwrap();
    universe.call_sc_block(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        Slot::new(1, 1),
        operation,
    );
    finalized_waitpoint.wait();

    // Get the events that give us the gas usage (refer to source in ts) without fetching the first slot because it emit a event with an address.
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            start: Some(Slot::new(1, 1)),
            ..Default::default()
        });
    assert!(!events.is_empty());
    // Check that we always subtract gas through the execution (even in sub calls)
    let events_formatted = events
        .iter()
        .map(|event| event.data.parse::<u64>().unwrap())
        .collect::<Vec<_>>();
    let mut sorted_events = events_formatted.clone();
    sorted_events.sort_by_key(|event| Reverse(*event));
    assert_eq!(
        events_formatted, sorted_events,
        "Gas is not going down through the execution."
    );
}

/// Test that the `query_state` event budget is shared across the batch.
///
/// Two identical `Events` items with `max_event_count = 1`: the first one takes
/// the single budgeted event, the second one gets a per-item `TooLargeResponse`
/// error instead of fetching. Same setup as `test_nested_call_gas_usage`, which
/// guarantees a non-empty event flow.
#[test]
fn test_query_state_events_budget_shared() {
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |_| Some(Amount::from_str("100").unwrap()));

            ledger_controller
                .expect_entry_exists()
                .times(2)
                .returning(move |_| false);

            ledger_controller
                .expect_entry_exists()
                .times(1)
                .returning(move |_| true);
        });
    let saved_bytecode = expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        Some(Slot::new(1, 1)),
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        None,
    );
    foreign_controllers
        .final_state
        .write()
        .expect_get_fingerprint()
        .returning(move || Hash::compute_from(b""));
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/nested_call.wasm"),
        include_bytes!("./wasm/test.wasm"),
    );
    finalized_waitpoint.wait();
    let address = universe.get_address_sc_deployed(Slot::new(1, 0));

    // Call the function test of the smart contract
    let operation = ExecutionTestUniverse::create_call_sc_operation(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        10000000,
        Amount::from_str("0").unwrap(),
        Amount::from_str("0").unwrap(),
        Address::from_str(&address).unwrap(),
        String::from("test"),
        address.as_bytes().to_vec(),
    )
    .unwrap();
    universe.call_sc_block(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        Slot::new(1, 1),
        operation,
    );
    finalized_waitpoint.wait();

    let filter = || EventFilter {
        start: Some(Slot::new(1, 1)),
        ..Default::default()
    };
    let resp = universe
        .module_controller
        .query_state(ExecutionQueryRequest {
            requests: vec![
                ExecutionQueryRequestItem::Events(filter()),
                ExecutionQueryRequestItem::Events(filter()),
            ],
            max_response_size: usize::MAX,
            max_event_count: Some(1),
            query_state_deadline_ms: None,
        });
    assert_eq!(resp.responses.len(), 2);
    match &resp.responses[0] {
        Ok(ExecutionQueryResponseItem::Events(events)) => {
            assert_eq!(events.len(), 1, "first item should take the budgeted event")
        }
        _ => panic!("first Events item should succeed"),
    }
    match &resp.responses[1] {
        Err(ExecutionQueryError::TooLargeResponse(_)) => {}
        _ => panic!("second Events item should hit the budget"),
    }
}

/// Test the query_state wall-clock deadline: a 0 ms deadline lets the first item
/// evaluate and errors out every following item (deterministic, no timing);
/// `None` disables the deadline entirely.
#[test]
fn test_query_state_deadline() {
    let exec_cfg = ExecutionConfig::default();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    foreign_controllers
        .final_state
        .write()
        .expect_get_fingerprint()
        .returning(move || Hash::compute_from(b""));
    let universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    // 0 ms deadline: first item evaluates, every following item errors.
    let resp = universe
        .module_controller
        .query_state(ExecutionQueryRequest {
            requests: vec![
                ExecutionQueryRequestItem::Events(EventFilter::default()),
                ExecutionQueryRequestItem::Events(EventFilter::default()),
                ExecutionQueryRequestItem::Events(EventFilter::default()),
            ],
            max_response_size: usize::MAX,
            max_event_count: None,
            query_state_deadline_ms: Some(0),
        });
    assert_eq!(resp.responses.len(), 3);
    assert!(
        resp.responses[0].is_ok(),
        "first item should evaluate despite the deadline"
    );
    for (i, r) in resp.responses.iter().enumerate().skip(1) {
        assert!(
            matches!(r, Err(ExecutionQueryError::TooLargeResponse(_))),
            "item {i} past the deadline should error"
        );
    }

    // None: whole batch evaluates (no deadline).
    let resp = universe
        .module_controller
        .query_state(ExecutionQueryRequest {
            requests: vec![
                ExecutionQueryRequestItem::Events(EventFilter::default()),
                ExecutionQueryRequestItem::Events(EventFilter::default()),
            ],
            max_response_size: usize::MAX,
            max_event_count: None,
            query_state_deadline_ms: None,
        });
    assert_eq!(resp.responses.len(), 2);
    assert!(resp.responses[0].is_ok());
    assert!(resp.responses[1].is_ok());
}

// Fixture for the finite response-budget tests below; no contract execution is needed.
fn response_budget_universe() -> (ExecutionTestUniverse, Address) {
    let mut controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut controllers.selector_controller);
    controllers.ledger_controller.set_expectations(|ledger| {
        ledger
            .expect_get_bytecode()
            .return_const(Some(Bytecode(b"abcdef".to_vec())));
        ledger
            .expect_get_data_entry()
            .returning(|_, key| match key {
                b"four" => Some(b"1234".to_vec()),
                b"one" => Some(b"x".to_vec()),
                b"large" => Some(vec![0; 11]),
                b"empty" => Some(Vec::new()),
                _ => None,
            });
    });
    final_state_boilerplate(
        &mut controllers.final_state,
        controllers.db.clone(),
        &controllers.selector_controller,
        &mut controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    controllers
        .final_state
        .write()
        .expect_get_fingerprint()
        .return_const(Hash::compute_from(b"response budget"));
    let config = ExecutionConfig {
        genesis_timestamp: massa_time::MassaTime::now()
            .saturating_add(massa_time::MassaTime::from_millis(60_000)),
        ..Default::default()
    };
    let address = Address::from_public_key(&KeyPair::from_str(TEST_SK_1).unwrap().get_public_key());
    (ExecutionTestUniverse::new(controllers, config), address)
}

#[test]
fn query_state_response_budget_exact_boundary() {
    let (universe, addr) = response_budget_universe();
    let response = universe
        .module_controller
        .query_state(ExecutionQueryRequest {
            requests: vec![
                ExecutionQueryRequestItem::AddressBytecodeFinal(addr),
                ExecutionQueryRequestItem::AddressDatastoreValueCandidate {
                    addr,
                    key: b"four".to_vec(),
                },
                ExecutionQueryRequestItem::AddressDatastoreValueFinal {
                    addr,
                    key: b"one".to_vec(),
                },
                ExecutionQueryRequestItem::AddressExistsFinal(addr),
            ],
            max_response_size: 10,
            max_event_count: None,
            query_state_deadline_ms: None,
        });
    assert_eq!(response.responses.len(), 4);
    assert!(
        matches!(&response.responses[0], Ok(ExecutionQueryResponseItem::Bytecode(code)) if code.0 == b"abcdef")
    );
    assert!(
        matches!(&response.responses[1], Ok(ExecutionQueryResponseItem::DatastoreValue(value)) if value == b"1234")
    );
    assert!(matches!(
        &response.responses[2],
        Err(ExecutionQueryError::TooLargeResponse(_))
    ));
    assert!(matches!(
        response.responses[3],
        Ok(ExecutionQueryResponseItem::Boolean(true))
    ));
    assert_eq!(
        response.final_state_fingerprint,
        Hash::compute_from(b"response budget")
    );
    assert_eq!(response.final_cursor.period, 0);
    assert_eq!(response.candidate_cursor.period, 0);
}

#[test]
fn query_state_response_budget_rejected_items() {
    let (universe, addr) = response_budget_universe();
    let response = universe
        .module_controller
        .query_state(ExecutionQueryRequest {
            requests: vec![
                ExecutionQueryRequestItem::AddressDatastoreValueFinal {
                    addr,
                    key: b"large".to_vec(),
                },
                ExecutionQueryRequestItem::AddressDatastoreValueFinal {
                    addr,
                    key: b"four".to_vec(),
                },
                ExecutionQueryRequestItem::AddressDatastoreValueCandidate {
                    addr,
                    key: b"missing".to_vec(),
                },
                ExecutionQueryRequestItem::AddressBytecodeCandidate(addr),
            ],
            max_response_size: 10,
            max_event_count: None,
            query_state_deadline_ms: None,
        });
    assert_eq!(response.responses.len(), 4);
    assert!(matches!(
        &response.responses[0],
        Err(ExecutionQueryError::TooLargeResponse(_))
    ));
    assert!(
        matches!(&response.responses[1], Ok(ExecutionQueryResponseItem::DatastoreValue(value)) if value == b"1234")
    );
    assert!(matches!(
        &response.responses[2],
        Err(ExecutionQueryError::NotFound(_))
    ));
    assert!(
        matches!(&response.responses[3], Ok(ExecutionQueryResponseItem::Bytecode(code)) if code.0 == b"abcdef")
    );
}

#[test]
fn query_state_response_budget_zero_and_reset() {
    let (universe, addr) = response_budget_universe();
    let response = universe
        .module_controller
        .query_state(ExecutionQueryRequest {
            requests: vec![
                ExecutionQueryRequestItem::AddressDatastoreValueFinal {
                    addr,
                    key: b"empty".to_vec(),
                },
                ExecutionQueryRequestItem::AddressBytecodeFinal(addr),
                ExecutionQueryRequestItem::AddressExistsCandidate(addr),
            ],
            max_response_size: 0,
            max_event_count: None,
            query_state_deadline_ms: None,
        });
    assert_eq!(response.responses.len(), 3);
    assert!(
        matches!(&response.responses[0], Ok(ExecutionQueryResponseItem::DatastoreValue(value)) if value.is_empty())
    );
    assert!(matches!(
        &response.responses[1],
        Err(ExecutionQueryError::TooLargeResponse(_))
    ));
    assert!(matches!(
        response.responses[2],
        Ok(ExecutionQueryResponseItem::Boolean(true))
    ));
    for _ in 0..2 {
        let response = universe
            .module_controller
            .query_state(ExecutionQueryRequest {
                requests: vec![
                    ExecutionQueryRequestItem::AddressBytecodeCandidate(addr),
                    ExecutionQueryRequestItem::AddressDatastoreValueFinal {
                        addr,
                        key: b"four".to_vec(),
                    },
                ],
                max_response_size: 10,
                max_event_count: None,
                query_state_deadline_ms: None,
            });
        assert_eq!(response.responses.len(), 2);
        assert!(
            matches!(&response.responses[0], Ok(ExecutionQueryResponseItem::Bytecode(code)) if code.0 == b"abcdef")
        );
        assert!(
            matches!(&response.responses[1], Ok(ExecutionQueryResponseItem::DatastoreValue(value)) if value == b"1234")
        );
    }
}

/// Test the recursion depth limit in nested calls using call SC operation
///
/// We call a smart contract that has a nested function call, while setting the max_recursive_calls_depth to 0.
/// We expect the execution of the smart contract call to fail with a message that the recursion depth limit was reached.
#[test]
fn test_nested_call_recursion_limit_reached() {
    // setup the period duration
    let exec_cfg = ExecutionConfig {
        max_recursive_calls_depth: 0, // This limit will be reached
        ..Default::default()
    };

    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |_| Some(Amount::from_str("100").unwrap()));

            ledger_controller
                .expect_entry_exists()
                .times(2)
                .returning(move |_| false);

            ledger_controller
                .expect_entry_exists()
                .times(1)
                .returning(move |_| true);
        });
    let saved_bytecode = expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        Some(Slot::new(1, 1)),
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/nested_call.wasm"),
        include_bytes!("./wasm/test.wasm"),
    );
    finalized_waitpoint.wait();
    let address = universe.get_address_sc_deployed(Slot::new(1, 0));

    // Call the function test of the smart contract
    let operation = ExecutionTestUniverse::create_call_sc_operation(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        10000000,
        Amount::from_str("0").unwrap(),
        Amount::from_str("0").unwrap(),
        Address::from_str(&address).unwrap(),
        String::from("test"),
        address.as_bytes().to_vec(),
    )
    .unwrap();
    universe.call_sc_block(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        Slot::new(1, 1),
        operation,
    );
    finalized_waitpoint.wait();

    // Get the events of the smart contract execution. We expect the call to have failed, so we check for the error message.
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            start: Some(Slot::new(1, 1)),
            ..Default::default()
        });
    assert!(events.len() >= 2);
    //println!("events: {:?}", events);
    assert!(events[1].data.contains("recursion depth limit reached"));
}

#[test]
fn test_nested_call_recursion_limit_reached_10() {
    // setup the period duration
    let exec_cfg = ExecutionConfig {
        max_recursive_calls_depth: 10, // This limit will be reached
        ..Default::default()
    };

    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |_| Some(Amount::from_str("100").unwrap()));

            ledger_controller
                .expect_entry_exists()
                .times(2)
                .returning(move |_| false);

            ledger_controller
                .expect_entry_exists()
                .times(1)
                .returning(move |_| true);
        });
    let saved_bytecode = expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        Some(Slot::new(1, 1)),
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/nested_call.wasm"),
        include_bytes!("./wasm/nested_calls_too_many.wasm"),
    );
    finalized_waitpoint.wait();
    let address = universe.get_address_sc_deployed(Slot::new(1, 0));

    // Call the function test of the smart contract
    let operation = ExecutionTestUniverse::create_call_sc_operation(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        10000000,
        Amount::from_str("0").unwrap(),
        Amount::from_str("0").unwrap(),
        Address::from_str(&address).unwrap(),
        String::from("test"),
        address.as_bytes().to_vec(),
    )
    .unwrap();
    universe.call_sc_block(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        Slot::new(1, 1),
        operation,
    );
    finalized_waitpoint.wait();

    // Get the events of the smart contract execution.
    //We expect the call to have failed, so we check for the error message.
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            start: Some(Slot::new(1, 1)),
            ..Default::default()
        });
    assert!(events.len() >= 2);
    // println!("events[1].data: {:?}", events[1].data);
    // we match the whole error message (but the operation id)
    // to make sure both the message and its length are correct
    let regex_str = r#"^\{"massa_execution_error":"Runtime error: runtime error when executing operation O[0-9A-Za-z]*: VM Error in CallSC context: Depth error: recursion depth limit reached"\}$"#;
    let regex = Regex::new(regex_str).unwrap();
    let data = &events[1].data;
    // println!("regx: {:?}", regex_str);
    // println!("data: {:?}", data);
    assert!(regex.is_match(data));
}

/// Test the recursion depth limit in nested calls using call SC operation
///
/// We call a smart contract that has a nested function call, while setting the max_recursive_calls_depth to 2.
/// We expect the execution of the smart contract call to succeed as the recursion depth limit was not reached.
#[test]
fn test_nested_call_recursion_limit_not_reached() {
    // setup the period duration
    let exec_cfg = ExecutionConfig {
        max_recursive_calls_depth: 2, // This limit will not be reached
        ..Default::default()
    };

    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |_| Some(Amount::from_str("100").unwrap()));

            ledger_controller
                .expect_entry_exists()
                .times(2)
                .returning(move |_| false);

            ledger_controller
                .expect_entry_exists()
                .times(1)
                .returning(move |_| true);
        });
    let saved_bytecode = expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        Some(Slot::new(1, 1)),
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/nested_call.wasm"),
        include_bytes!("./wasm/test.wasm"),
    );
    finalized_waitpoint.wait();
    let address = universe.get_address_sc_deployed(Slot::new(1, 0));

    // Call the function test of the smart contract
    let operation = ExecutionTestUniverse::create_call_sc_operation(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        10000000,
        Amount::from_str("0").unwrap(),
        Amount::from_str("0").unwrap(),
        Address::from_str(&address).unwrap(),
        String::from("test"),
        address.as_bytes().to_vec(),
    )
    .unwrap();
    universe.call_sc_block(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        Slot::new(1, 1),
        operation,
    );
    finalized_waitpoint.wait();

    // Get the events. We expect the call to have succeeded, so we check for the length of the events.
    // The smart contract emits 4 events in total, (to check gas usage), so we expect at least 4 events,
    // and none of them should contain the error message.
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            start: Some(Slot::new(1, 1)),
            ..Default::default()
        });
    assert!(events.len() >= 4);
    for event in events.iter() {
        assert!(!event.data.contains("recursion depth limit reached"));
    }
}

/// Test the ABI get call coins
///
/// Deploy an SC with a method `test` that generate an event saying how many coins he received
/// Calling the SC in a second time
#[test]
fn test_get_call_coins() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |_| Some(Amount::from_str("100").unwrap()));

            ledger_controller
                .expect_entry_exists()
                .times(2)
                .returning(move |_| false);

            ledger_controller
                .expect_entry_exists()
                .times(1)
                .returning(move |_| true);
        });

    selector_boilerplate(&mut foreign_controllers.selector_controller);
    let saved_bytecode = expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        Some(Slot::new(1, 1)),
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        None,
    );
    foreign_controllers
        .final_state
        .write()
        .expect_get_ops_exec_status()
        .returning(move |_| vec![Some(true)]);

    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/get_call_coins_main.wasm"),
        include_bytes!("./wasm/get_call_coins_test.wasm"),
    );
    finalized_waitpoint.wait();
    let address = universe.get_address_sc_deployed(Slot::new(1, 0));

    // Call the function test of the smart contract
    let coins_sent = Amount::from_str("10").unwrap();
    let operation = ExecutionTestUniverse::create_call_sc_operation(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        10000000,
        Amount::from_str("0").unwrap(),
        coins_sent,
        Address::from_str(&address).unwrap(),
        String::from("test"),
        address.as_bytes().to_vec(),
    )
    .unwrap();
    universe.call_sc_block(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        Slot::new(1, 1),
        operation.clone(),
    );
    finalized_waitpoint.wait();
    // Get the events that give us the gas usage (refer to source in ts) without fetching the first slot because it emit a event with an address.
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            start: Some(Slot::new(1, 1)),
            ..Default::default()
        });
    assert!(events[0].data.contains(&format!(
        "tokens sent to the SC during the call : {}",
        coins_sent.to_raw()
    )));
    let (op_candidate, op_final) = universe
        .module_controller
        .get_ops_exec_status(&[operation.id])[0];

    // match the events
    assert!(
        op_candidate == Some(true) && op_final == Some(true),
        "Expected operation not found or not successfully executed"
    );
}

/// # Context
///
/// Functional test for asynchronous messages sending and handling
///
/// 1. a block is created containing an `execute_sc` operation
/// 2. this operation executes the `send_message` of the smart contract
/// 3. `send_message` stores the `receive_message` of the smart contract on the block
/// 4. `receive_message` contains the message handler function
/// 5. `send_message` sends a message to the `receive_message` address
/// 6. we set the created block as finalized so the message is actually sent
/// 7. we execute the following slots for 300 milliseconds to reach the message execution period
/// 8. once the execution period is over we stop the execution controller
/// 9. we retrieve the events emitted by smart contract, filtered by the message execution period
/// 10. `receive_message` handler function should have emitted an event
/// 11. we check if they are events
/// 12. if they are some, we verify that the data has the correct value
///
#[test]
fn send_and_receive_async_message() {
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    // TODO: add some context for this override
    foreign_controllers
        .selector_controller
        .set_expectations(|selector_controller| {
            selector_controller
                .expect_get_producer()
                .returning(move |_| {
                    Ok(Address::from_public_key(
                        &KeyPair::from_str(TEST_SK_2).unwrap().get_public_key(),
                    ))
                });
        });

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |_| Some(Amount::from_str("100").unwrap()));

            ledger_controller
                .expect_entry_exists()
                .times(2)
                .returning(move |_| false);

            ledger_controller
                .expect_entry_exists()
                .returning(move |_| true);
        });
    let saved_bytecode = Arc::new(RwLock::new(None));
    let saved_bytecode_edit = saved_bytecode.clone();
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();

    let destination = match *CHAINID {
        77 => Address::from_str("AS12jc7fTsSKwQ9hSk97C3iMNgNT1XrrD6MjSJRJZ4NE53YgQ4kFV").unwrap(),
        77658366 => {
            Address::from_str("AS12DSPbsNvvdP1ScCivmKpbQfcJJ3tCQFkNb8ewkRuNjsgoL2AeQ").unwrap()
        }
        77658377 => {
            Address::from_str("AS1TSK5LMSvqHvz2Sn7MmQRBUaUnBbzg244V1BmecUdoDS9gKAwy").unwrap()
        }
        _ => panic!("CHAINID not supported"),
    };

    // Expected message from SC: send_message.ts (see massa unit tests src repo)
    let message = AsyncMessage {
        emission_slot: Slot {
            period: 1,
            thread: 0,
        },
        emission_index: 0,
        sender: Address::from_str("AU1TyzwHarZMQSVJgxku8co7xjrRLnH74nFbNpoqNd98YhJkWgi").unwrap(),
        // Note: generated address (from send_message.ts createSC call)
        //       this can changes when modification to the final state are done (see create_new_sc_address function)
        destination,
        function: String::from("receive"),
        // value from SC: send_message.ts
        max_gas: 3000000,
        fee: Amount::from_raw(1),
        coins: Amount::from_raw(100),
        validity_start: Slot {
            period: 1,
            thread: 1,
        },
        validity_end: Slot {
            period: 20,
            thread: 20,
        },
        function_params: vec![42, 42, 42, 42],
        trigger: None,
        can_be_executed: true,
    };
    let message_cloned = message.clone();
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            {
                let mut saved_bytecode = saved_bytecode_edit.write();
                *saved_bytecode = Some(changes.ledger_changes.get_bytecode_updates()[0].clone());
            }
            assert_eq!(changes.async_pool_changes.0.len(), 1);
            println!("changes: {:?}", changes.async_pool_changes.0);
            assert_eq!(
                changes.async_pool_changes.0.first_key_value().unwrap().1,
                &massa_models::types::SetUpdateOrDelete::Set(message_cloned.clone())
            );
            assert_eq!(
                changes.async_pool_changes.0.first_key_value().unwrap().0,
                &message_cloned.compute_id()
            );
            finalized_waitpoint_trigger_handle.trigger();
        });

    let finalized_waitpoint_trigger_handle2 = finalized_waitpoint.get_trigger_handle();
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 1)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            match changes.ledger_changes.0.get(&destination).unwrap() {
                // sc has received the coins (0.0000001)
                SetUpdateOrDelete::Update(change_sc_update) => {
                    assert_eq!(
                        change_sc_update.balance,
                        SetOrKeep::Set(Amount::from_str("100.0000001").unwrap())
                    );
                }
                _ => panic!("wrong change type"),
            }

            match changes.async_pool_changes.0.first_key_value().unwrap().1 {
                SetUpdateOrDelete::Delete => {
                    // msg was deleted
                }
                _ => panic!("wrong change type"),
            }

            finalized_waitpoint_trigger_handle2.trigger();
        });

    let mut async_pool = AsyncPool::new(AsyncPoolConfig::default(), foreign_controllers.db.clone());
    let mut changes = BTreeMap::default();
    changes.insert(
        (
            Reverse(Ratio::new(1, 100000)),
            Slot {
                period: 1,
                thread: 0,
            },
            0,
        ),
        massa_models::types::SetUpdateOrDelete::Set(message),
    );
    let mut db_batch = DBBatch::default();
    async_pool.apply_changes_to_batch(&AsyncPoolChanges(changes), &mut db_batch);
    foreign_controllers
        .db
        .write()
        .write_batch(db_batch, DBBatch::default(), Some(Slot::new(1, 0)));
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        Some(async_pool),
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());

    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/send_message.wasm"),
        include_bytes!("./wasm/receive_message.wasm"),
    );
    finalized_waitpoint.wait();

    let keypair = KeyPair::from_str(TEST_SK_2).unwrap();
    let block =
        ExecutionTestUniverse::create_block(&keypair, Slot::new(1, 1), vec![], vec![], vec![]);

    universe.send_and_finalize(&keypair, block, None);
    finalized_waitpoint.wait();
    // retrieve events emitted by smart contracts
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            start: Some(Slot::new(1, 1)),
            end: Some(Slot::new(20, 1)),
            ..Default::default()
        });
    // match the events
    assert!(events.len() == 1, "One event was expected");
    assert_eq!(events[0].data, "message correctly received: 42,42,42,42");
}

#[test]
fn send_and_receive_async_message_expired() {
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    foreign_controllers
        .selector_controller
        .set_expectations(|selector_controller| {
            selector_controller
                .expect_get_producer()
                .returning(move |_| {
                    Ok(Address::from_public_key(
                        &KeyPair::from_str(TEST_SK_1).unwrap().get_public_key(),
                    ))
                });
        });

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |_| Some(Amount::from_str("100").unwrap()));

            ledger_controller
                .expect_entry_exists()
                .times(2)
                .returning(move |_| false);

            ledger_controller
                .expect_entry_exists()
                .returning(move |_| true);
        });
    let saved_bytecode = Arc::new(RwLock::new(None));
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();

    // Expected message from SC: send_message.ts (see massa unit tests src repo)
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            //println!("changes S (1 0): {:?}", changes);
            assert_eq!(
                changes.async_pool_changes,
                AsyncPoolChanges(BTreeMap::new())
            );
            finalized_waitpoint_trigger_handle.trigger();
        });

    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());

    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/send_message_expired.wasm"),
        include_bytes!("./wasm/receive_message.wasm"),
    );
    println!("waiting for finalized");
    finalized_waitpoint.wait();

    // retrieve events emitted by smart contracts
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            start: Some(Slot::new(1, 0)),
            end: Some(Slot::new(1, 1)),
            ..Default::default()
        });
    // match the events
    assert!(events.len() == 1, "One event was expected");
    assert!(events[0]
        .data
        .contains("validity end is earlier than the validity start"));
}

#[test]
fn send_and_receive_async_message_expired_2() {
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    foreign_controllers
        .selector_controller
        .set_expectations(|selector_controller| {
            selector_controller
                .expect_get_producer()
                .returning(move |_| {
                    Ok(Address::from_public_key(
                        &KeyPair::from_str(TEST_SK_1).unwrap().get_public_key(),
                    ))
                });
        });

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |_| Some(Amount::from_str("100").unwrap()));

            ledger_controller
                .expect_entry_exists()
                .times(2)
                .returning(move |_| false);

            ledger_controller
                .expect_entry_exists()
                .returning(move |_| true);
        });
    let saved_bytecode = Arc::new(RwLock::new(None));
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();

    // Expected message from SC: send_message.ts (see massa unit tests src repo)
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            assert_eq!(
                changes.async_pool_changes,
                AsyncPoolChanges(BTreeMap::new())
            );
            finalized_waitpoint_trigger_handle.trigger();
        });

    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());

    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/send_message_expired_2.wasm"),
        include_bytes!("./wasm/receive_message.wasm"),
    );
    println!("waiting for finalized");
    finalized_waitpoint.wait();

    // retrieve events emitted by smart contracts
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            start: Some(Slot::new(1, 0)),
            end: Some(Slot::new(1, 1)),
            ..Default::default()
        });
    // match the events
    assert!(events.len() == 1, "One event was expected");
    assert!(events[0]
        .data
        .contains("validity end is earlier than the current slot"));
}

#[test]
fn send_and_receive_async_message_without_init_gas() {
    let mut exec_cfg = ExecutionConfig::default();
    exec_cfg.gas_costs.max_instance_cost = 4000000;

    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    foreign_controllers
        .selector_controller
        .set_expectations(|selector_controller| {
            selector_controller
                .expect_get_producer()
                .returning(move |_| {
                    Ok(Address::from_public_key(
                        &KeyPair::from_str(TEST_SK_1).unwrap().get_public_key(),
                    ))
                });
        });

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |_| Some(Amount::from_str("100").unwrap()));

            ledger_controller
                .expect_entry_exists()
                .times(2)
                .returning(move |_| false);

            ledger_controller
                .expect_entry_exists()
                .returning(move |_| true);
        });
    let saved_bytecode = Arc::new(RwLock::new(None));
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();

    // Expected message from SC: send_message.ts (see massa unit tests src repo)
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            assert_eq!(
                changes.async_pool_changes,
                AsyncPoolChanges(BTreeMap::new())
            );
            finalized_waitpoint_trigger_handle.trigger();
        });

    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());

    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/send_message.wasm"),
        include_bytes!("./wasm/receive_message.wasm"),
    );
    println!("waiting for finalized");
    finalized_waitpoint.wait();

    // retrieve events emitted by smart contracts
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            start: Some(Slot::new(1, 0)),
            end: Some(Slot::new(1, 1)),
            ..Default::default()
        });
    // match the events
    assert!(events.len() == 1, "One event was expected");
    assert!(events[0]
        .data
        .contains("max gas is lower than the minimum instance cost"));
}

#[test]
fn cancel_async_message() {
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    foreign_controllers
        .selector_controller
        .set_expectations(|selector_controller| {
            selector_controller
                .expect_get_producer()
                .returning(move |_| {
                    Ok(Address::from_public_key(
                        &KeyPair::from_str(TEST_SK_2).unwrap().get_public_key(),
                    ))
                });
        });

    let saved_bytecode = Arc::new(RwLock::new(None));
    let saved_bytecode_edit = saved_bytecode.clone();
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();
    let sender_addr =
        Address::from_str("AU1TyzwHarZMQSVJgxku8co7xjrRLnH74nFbNpoqNd98YhJkWgi").unwrap();
    let message = AsyncMessage {
        emission_slot: Slot {
            period: 1,
            thread: 0,
        },
        emission_index: 0,
        sender: sender_addr,
        destination: Address::from_str("AU12mzL2UWroPV7zzHpwHnnF74op9Gtw7H55fAmXMnCuVZTFSjZCA")
            .unwrap(),
        function: String::from("receive"),
        max_gas: 3000000,
        fee: Amount::from_raw(1),
        coins: Amount::from_raw(100),
        validity_start: Slot {
            period: 1,
            thread: 1,
        },
        validity_end: Slot {
            period: 20,
            thread: 20,
        },
        function_params: vec![42, 42, 42, 42],
        trigger: None,
        can_be_executed: true,
    };
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            {
                let mut saved_bytecode = saved_bytecode_edit.write();
                *saved_bytecode = Some(changes.ledger_changes.get_bytecode_updates()[0].clone());
            }
            assert_eq!(
                changes.ledger_changes.0.get(&sender_addr).unwrap(),
                &SetUpdateOrDelete::Update(LedgerEntryUpdate {
                    balance: SetOrKeep::Set(Amount::from_str("90.262165227").unwrap()),
                    bytecode: massa_models::types::SetOrKeep::Keep,
                    datastore: BTreeMap::new()
                })
            );

            finalized_waitpoint_trigger_handle.trigger();
        });

    let finalized_waitpoint_trigger_handle2 = finalized_waitpoint.get_trigger_handle();
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 1)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            match changes.ledger_changes.0.get(&sender_addr).unwrap() {
                // at slot (1,1) msg was canceled so sender has received the coins (0.0000001)
                // sender has received the coins (0.0000001)
                SetUpdateOrDelete::Update(change_sender_update) => {
                    assert_eq!(
                        change_sender_update.balance,
                        SetOrKeep::Set(Amount::from_str("100.0000001").unwrap())
                    );
                }
                _ => panic!("wrong change type"),
            }

            match changes.async_pool_changes.0.first_key_value().unwrap().1 {
                SetUpdateOrDelete::Delete => {
                    // msg was deleted
                }
                _ => panic!("wrong change type"),
            }

            finalized_waitpoint_trigger_handle2.trigger();
        });

    let mut async_pool = AsyncPool::new(AsyncPoolConfig::default(), foreign_controllers.db.clone());
    let mut changes = BTreeMap::default();
    changes.insert(
        (
            Reverse(Ratio::new(1, 100000)),
            Slot {
                period: 1,
                thread: 0,
            },
            0,
        ),
        massa_models::types::SetUpdateOrDelete::Set(message),
    );
    let mut db_batch = DBBatch::default();
    async_pool.apply_changes_to_batch(&AsyncPoolChanges(changes), &mut db_batch);
    foreign_controllers
        .db
        .write()
        .write_batch(db_batch, DBBatch::default(), Some(Slot::new(1, 0)));
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        Some(async_pool),
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());

    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/send_message.wasm"),
        include_bytes!("./wasm/receive_message.wasm"),
    );
    finalized_waitpoint.wait();

    let keypair = KeyPair::from_str(TEST_SK_2).unwrap();
    let block =
        ExecutionTestUniverse::create_block(&keypair, Slot::new(1, 1), vec![], vec![], vec![]);

    universe.send_and_finalize(&keypair, block, None);
    finalized_waitpoint.wait();

    // Sleep to wait (1,1) candidate slot to be executed. We don't have a mock to waitpoint on or empty block
    std::thread::sleep(Duration::from_millis(exec_cfg.t0.as_millis()));
    // retrieve events emitted by smart contracts
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            start: Some(Slot::new(1, 1)),
            end: Some(Slot::new(20, 1)),
            ..Default::default()
        });
    assert!(events[0].data.contains(" is not a smart contract address"));
}

#[test]
fn deferred_calls() {
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    // TODO: add some context for this override
    foreign_controllers
        .selector_controller
        .set_expectations(|selector_controller| {
            selector_controller
                .expect_get_producer()
                .returning(move |_| {
                    Ok(Address::from_public_key(
                        &KeyPair::from_str(TEST_SK_2).unwrap().get_public_key(),
                    ))
                });
        });

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |_| Some(Amount::from_str("100").unwrap()));

            ledger_controller
                .expect_entry_exists()
                .times(2)
                .returning(move |_| false);

            ledger_controller
                .expect_entry_exists()
                .returning(move |_| true);
        });
    let saved_bytecode = Arc::new(RwLock::new(None));
    let saved_bytecode_edit = saved_bytecode.clone();
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();

    let destination = match *CHAINID {
        77 => Address::from_str("AS12jc7fTsSKwQ9hSk97C3iMNgNT1XrrD6MjSJRJZ4NE53YgQ4kFV").unwrap(),
        77658366 => {
            Address::from_str("AS12DSPbsNvvdP1ScCivmKpbQfcJJ3tCQFkNb8ewkRuNjsgoL2AeQ").unwrap()
        }
        77658377 => {
            Address::from_str("AS127QtY6Hzm6BnJc9wqCBfPNvEH9fKer3LiMNNQmcX3MzLwCL6G6").unwrap()
        }
        _ => panic!("CHAINID not supported"),
    };

    let target_slot = Slot {
        period: 1,
        thread: 1,
    };

    let call = DeferredCall {
        sender_address: Address::from_str("AU1TyzwHarZMQSVJgxku8co7xjrRLnH74nFbNpoqNd98YhJkWgi")
            .unwrap(),
        target_slot,
        target_address: destination,
        target_function: "receive".to_string(),
        parameters: vec![42, 42, 42, 42],
        coins: Amount::from_raw(100),
        max_gas: 2_300_000,
        fee: Amount::from_raw(1),
        cancelled: false,
    };

    let call2 = DeferredCall {
        sender_address: Address::from_str("AU1TyzwHarZMQSVJgxku8co7xjrRLnH74nFbNpoqNd98YhJkWgi")
            .unwrap(),
        target_slot: Slot {
            period: 8,
            thread: 1,
        },
        target_address: destination,
        target_function: "tata".to_string(),
        parameters: vec![42, 42, 42, 42],
        coins: Amount::from_raw(100),
        max_gas: 700_000,
        fee: Amount::from_raw(1),
        cancelled: false,
    };

    let call_id =
        DeferredCallId::new(0, target_slot, 0, "trail_hash".to_string().as_bytes()).unwrap();

    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            {
                let mut saved_bytecode = saved_bytecode_edit.write();
                *saved_bytecode = Some(changes.ledger_changes.get_bytecode_updates()[0].clone());
            }

            println!("changes: {:?}", changes.deferred_call_changes.slots_change);
            assert_eq!(changes.deferred_call_changes.slots_change.len(), 1);
            finalized_waitpoint_trigger_handle.trigger();
        });

    let finalized_waitpoint_trigger_handle2 = finalized_waitpoint.get_trigger_handle();
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 1)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            match changes.ledger_changes.0.get(&destination).unwrap() {
                // sc has received the coins (0.0000001)
                SetUpdateOrDelete::Update(change_sc_update) => {
                    assert_eq!(
                        change_sc_update.balance,
                        SetOrKeep::Set(Amount::from_str("100.0000001").unwrap())
                    );
                }
                _ => panic!("wrong change type"),
            }

            assert_eq!(changes.deferred_call_changes.slots_change.len(), 2);
            let (_slot, slot_change) = changes
                .deferred_call_changes
                .slots_change
                .first_key_value()
                .unwrap();

            let (_id, set_delete) = slot_change.calls.first_key_value().unwrap();
            // call was executed and then deleted
            assert_eq!(set_delete, &SetOrDelete::Delete);

            // // total gas was set to 700_000 (call2.max_gas)
            assert_eq!(
                changes.deferred_call_changes.effective_total_gas,
                SetOrKeep::Set(700_000)
            );
            finalized_waitpoint_trigger_handle2.trigger();
        });

    let registry = DeferredCallRegistry::new(
        foreign_controllers.db.clone(),
        DeferredCallsConfig::default(),
    );

    let mut defer_reg_slot_changes = DeferredRegistrySlotChanges {
        calls: BTreeMap::new(),
        effective_slot_gas: massa_deferred_calls::DeferredRegistryGasChange::Set(call.max_gas),
        base_fee: massa_deferred_calls::DeferredRegistryBaseFeeChange::Keep,
    };
    defer_reg_slot_changes.set_call(call_id.clone(), call.clone());

    let call_id2 = DeferredCallId::new(
        0,
        Slot {
            period: 8,
            thread: 1,
        },
        0,
        "trail_hash".to_string().as_bytes(),
    )
    .unwrap();

    let mut defer_reg_slot_changes2 = defer_reg_slot_changes.clone();
    defer_reg_slot_changes2.set_effective_slot_gas(call2.max_gas);
    defer_reg_slot_changes2.set_call(call_id2, call2.clone());

    let mut slot_changes = BTreeMap::default();
    slot_changes.insert(target_slot, defer_reg_slot_changes);

    slot_changes.insert(
        Slot {
            period: 8,
            thread: 1,
        },
        defer_reg_slot_changes2,
    );

    let mut db_batch = DBBatch::default();

    registry.apply_changes_to_batch(
        DeferredCallRegistryChanges {
            slots_change: slot_changes,
            effective_total_gas: SetOrKeep::Set(call.max_gas.saturating_add(call2.max_gas).into()),
            exec_stats: (0, 0, 0),
        },
        &mut db_batch,
    );

    foreign_controllers
        .db
        .write()
        .write_batch(db_batch, DBBatch::default(), Some(Slot::new(1, 0)));
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        Some(registry),
    );

    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());

    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/send_message.wasm"),
        include_bytes!("./wasm/receive_message.wasm"),
    );
    finalized_waitpoint.wait();

    let keypair = KeyPair::from_str(TEST_SK_2).unwrap();
    let block =
        ExecutionTestUniverse::create_block(&keypair, Slot::new(1, 1), vec![], vec![], vec![]);

    universe.send_and_finalize(&keypair, block, None);
    finalized_waitpoint.wait();
    // retrieve events emitted by smart contracts
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            start: Some(Slot::new(1, 1)),
            end: Some(Slot::new(20, 1)),
            ..Default::default()
        });

    // match the events
    assert!(events.len() == 1, "One event was expected");
    assert_eq!(events[0].data, "message correctly received: 42,42,42,42");
}

#[test]
fn deferred_call_register() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    let keypair2 = KeyPair::from_str(TEST_SK_3).unwrap();
    let saved_bytecode = Arc::new(RwLock::new(None));

    let db_lock = foreign_controllers.db.clone();

    let sender_addr =
        Address::from_str("AU1TyzwHarZMQSVJgxku8co7xjrRLnH74nFbNpoqNd98YhJkWgi").unwrap();

    let sender_addr_clone = sender_addr;

    dbg!(Address::from_public_key(&keypair2.get_public_key()).to_string());

    selector_boilerplate(&mut foreign_controllers.selector_controller);

    foreign_controllers
        .selector_controller
        .set_expectations(|selector_controller| {
            selector_controller
                .expect_get_producer()
                .returning(move |_| {
                    Ok(Address::from_public_key(
                        &KeyPair::from_str(TEST_SK_2).unwrap().get_public_key(),
                    ))
                });
        });

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |_| Some(Amount::from_str("100").unwrap()));
        });

    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            // assert sender was debited ( -10 coins) and -5.2866 for fees
            match changes.ledger_changes.0.get(&sender_addr_clone).unwrap() {
                SetUpdateOrDelete::Update(change_sc_update) => {
                    assert_eq!(
                        change_sc_update.balance,
                        SetOrKeep::Set(Amount::from_str("75.325165328").unwrap())
                    );
                }
                _ => panic!("wrong change type"),
            };

            {
                // manually write the deferred call to the db
                // then in the next slot (1,1) we will find and execute it
                let reg =
                    DeferredCallRegistry::new(db_lock.clone(), DeferredCallsConfig::default());
                let mut batch = DBBatch::default();
                reg.apply_changes_to_batch(changes.deferred_call_changes.clone(), &mut batch);
                db_lock
                    .write()
                    .write_batch(batch, DBBatch::default(), Some(Slot::new(1, 0)));
            }

            let slot_changes = changes
                .deferred_call_changes
                .slots_change
                .get(&Slot::new(1, 1))
                .unwrap();
            let _call = slot_changes.calls.first_key_value().unwrap().1;

            // assert total gas was set to 1050000 = (750_000 + 300_000) = (allocated gas + call gas)
            assert_eq!(
                changes.deferred_call_changes.effective_total_gas,
                SetOrKeep::Set(1050000)
            );

            //gas was set to 1050000 = (750_000 + 300_000) = (allocated gas + call gas)
            assert_eq!(slot_changes.get_effective_slot_gas().unwrap(), 1050000);

            finalized_waitpoint_trigger_handle.trigger();
        });

    let finalized_waitpoint_trigger_handle2 = finalized_waitpoint.get_trigger_handle();
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 1)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            match changes
                .ledger_changes
                .0
                .get(
                    &Address::from_str("AU1TyzwHarZMQSVJgxku8co7xjrRLnH74nFbNpoqNd98YhJkWgi")
                        .unwrap(),
                )
                .unwrap()
            {
                SetUpdateOrDelete::Update(change_sc_update) => {
                    assert_eq!(
                        change_sc_update.balance,
                        SetOrKeep::Set(Amount::from_str("110.1111").unwrap())
                    );
                }
                _ => panic!("wrong change type"),
            }

            assert_eq!(changes.deferred_call_changes.slots_change.len(), 2);
            let (_slot, slot_change) = changes
                .deferred_call_changes
                .slots_change
                .first_key_value()
                .unwrap();

            let (_id, set_delete) = slot_change.calls.first_key_value().unwrap();

            // call was executed and then deleted
            assert_eq!(set_delete, &SetOrDelete::Delete);

            // assert total gas was set to 0
            assert_eq!(
                changes.deferred_call_changes.effective_total_gas,
                SetOrKeep::Set(0)
            );
            finalized_waitpoint_trigger_handle2.trigger();
        });

    let registry = DeferredCallRegistry::new(
        foreign_controllers.db.clone(),
        DeferredCallsConfig::default(),
    );

    let mut defer_reg_slot_changes = DeferredRegistrySlotChanges {
        calls: BTreeMap::new(),
        effective_slot_gas: massa_deferred_calls::DeferredRegistryGasChange::Keep,
        base_fee: massa_deferred_calls::DeferredRegistryBaseFeeChange::Keep,
    };

    defer_reg_slot_changes.set_base_fee(Amount::from_str("0.000005").unwrap());

    let mut slot_changes = BTreeMap::default();
    slot_changes.insert(
        Slot {
            period: 1,
            thread: 1,
        },
        defer_reg_slot_changes,
    );

    let mut db_batch = DBBatch::default();

    registry.apply_changes_to_batch(
        DeferredCallRegistryChanges {
            slots_change: slot_changes,
            effective_total_gas: SetOrKeep::Keep,
            exec_stats: (0, 0, 0),
        },
        &mut db_batch,
    );

    foreign_controllers
        .db
        .write()
        .write_batch(db_batch, DBBatch::default(), Some(Slot::new(1, 0)));
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        Some(DeferredCallRegistry::new(
            foreign_controllers.db.clone(),
            DeferredCallsConfig::default(),
        )),
    );

    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    // abi call to register a deferred call
    universe.deploy_bytecode_block(
        &keypair,
        Slot::new(1, 0),
        include_bytes!("./wasm/deferred_call_register.wasm"),
        //unused
        include_bytes!("./wasm/use_builtins.wasm"),
    );
    finalized_waitpoint.wait();
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter::default());

    assert_eq!(events[0].data, "Deferred call registered");

    // call id in the register event
    let callid_event: String = events[1].data.clone();

    let _call_id = DeferredCallId::from_str(&callid_event).unwrap();

    let keypair = KeyPair::from_str(TEST_SK_2).unwrap();
    let block =
        ExecutionTestUniverse::create_block(&keypair, Slot::new(1, 1), vec![], vec![], vec![]);

    universe.send_and_finalize(&keypair, block, None);
    // match the events
    finalized_waitpoint.wait();
}

#[test]
fn deferred_call_register_fail() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let saved_bytecode = Arc::new(RwLock::new(None));
    let target_slot = Slot {
        period: 1,
        thread: 10,
    };

    selector_boilerplate(&mut foreign_controllers.selector_controller);

    foreign_controllers
        .selector_controller
        .set_expectations(|selector_controller| {
            selector_controller
                .expect_get_producer()
                .returning(move |_| {
                    Ok(Address::from_public_key(
                        &KeyPair::from_str(TEST_SK_2).unwrap().get_public_key(),
                    ))
                });
        });

    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            assert!(changes.deferred_call_changes.effective_total_gas == SetOrKeep::Keep);
            finalized_waitpoint_trigger_handle.trigger();
        });

    let finalized_waitpoint_trigger_handle2 = finalized_waitpoint.get_trigger_handle();
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 1)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            assert_eq!(changes.deferred_call_changes.slots_change.len(), 1);
            // deferred call was not register
            assert!(changes.deferred_call_changes.effective_total_gas == SetOrKeep::Keep);

            finalized_waitpoint_trigger_handle2.trigger();
        });

    let call = DeferredCall {
        sender_address: Address::from_str("AU1TyzwHarZMQSVJgxku8co7xjrRLnH74nFbNpoqNd98YhJkWgi")
            .unwrap(),
        target_slot,
        target_address: Address::from_str("AS12jc7fTsSKwQ9hSk97C3iMNgNT1XrrD6MjSJRJZ4NE53YgQ4kFV")
            .unwrap(),
        target_function: "toto".to_string(),
        parameters: vec![42, 42, 42, 42],
        coins: Amount::from_raw(100),
        max_gas: 500,
        fee: Amount::from_raw(1),
        cancelled: false,
    };

    let call_id =
        DeferredCallId::new(0, target_slot, 0, "trail_hash".to_string().as_bytes()).unwrap();
    let registry = DeferredCallRegistry::new(
        foreign_controllers.db.clone(),
        DeferredCallsConfig::default(),
    );

    let mut defer_reg_slot_changes = DeferredRegistrySlotChanges {
        calls: BTreeMap::new(),
        effective_slot_gas: massa_deferred_calls::DeferredRegistryGasChange::Set(500),
        base_fee: massa_deferred_calls::DeferredRegistryBaseFeeChange::Keep,
    };

    defer_reg_slot_changes.set_call(call_id.clone(), call.clone());

    let mut slot_changes = BTreeMap::default();
    slot_changes.insert(target_slot, defer_reg_slot_changes);

    let mut db_batch = DBBatch::default();

    registry.apply_changes_to_batch(
        DeferredCallRegistryChanges {
            slots_change: slot_changes,
            effective_total_gas: SetOrKeep::Set(2000),
            exec_stats: (0, 0, 0),
        },
        &mut db_batch,
    );

    foreign_controllers
        .db
        .write()
        .write_batch(db_batch, DBBatch::default(), Some(Slot::new(1, 0)));

    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        Some(registry),
    );

    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    let keypair = KeyPair::from_str(TEST_SK_2).unwrap();
    let block =
        ExecutionTestUniverse::create_block(&keypair, Slot::new(1, 0), vec![], vec![], vec![]);

    universe.send_and_finalize(&keypair, block, None);

    finalized_waitpoint.wait();

    // abi call to register a deferred call
    // the call want to book max_async_gas 1_000_000_000 so it fail because we already have a call at this slot with 500 gas
    universe.deploy_bytecode_block(
        &keypair,
        Slot::new(1, 1),
        include_bytes!("./wasm/deferred_call_register_fail.wasm"),
        //unused
        include_bytes!("./wasm/use_builtins.wasm"),
    );
    finalized_waitpoint.wait();
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            start: Some(Slot::new(1, 1)),
            end: Some(Slot::new(20, 1)),
            ..Default::default()
        });

    let ev = events[1].clone();
    assert!(ev.context.is_error);
    assert!(ev.data.contains("The Deferred call cannot be registered. Ensure that the target slot is not before/at the current slot nor too far in the future, and that it has at least max_gas available gas"));

    // // update base fee at slot 1,10
    // defer_reg_slot_changes.set_base_fee(Amount::from_str("0.0005").unwrap());

    // slot_changes.insert(target_slot, defer_reg_slot_changes);

    // let mut db_batch = DBBatch::default();

    // // reset total slot gas
    // registry.apply_changes_to_batch(
    //     DeferredRegistryChanges {
    //         slots_change: slot_changes,
    //         total_gas: SetOrKeep::Set(0),
    //     },
    //     &mut db_batch,
    // );

    // foreign_controllers
    //     .db
    //     .write()
    //     .write_batch(db_batch, DBBatch::default(), Some(Slot::new(1, 1)));

    // universe.deploy_bytecode_block(
    //     &keypair,
    //     Slot::new(1, 2),
    //     include_bytes!("./wasm/deferred_call_register_fail.wasm"),
    //     //unused
    //     include_bytes!("./wasm/use_builtins.wasm"),
    // );

    // let events = universe
    //     .module_controller
    //     .get_filtered_sc_output_event(EventFilter {
    //         start: Some(Slot::new(1, 1)),
    //         end: Some(Slot::new(20, 1)),
    //         ..Default::default()
    //     });

    // dbg!(&events);

    // let ev = events[1].clone();
}

#[test]
fn deferred_call_exists() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let target_slot = Slot {
        period: 10,
        thread: 1,
    };

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |_| Some(Amount::from_str("100").unwrap()));

            ledger_controller
                .expect_entry_exists()
                .times(2)
                .returning(move |_| false);

            ledger_controller
                .expect_entry_exists()
                .times(1)
                .returning(move |_| true);
        });

    selector_boilerplate(&mut foreign_controllers.selector_controller);

    let saved_bytecode = expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 1),
        Some(Slot::new(1, 2)),
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );

    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            assert!(changes.deferred_call_changes.effective_total_gas == SetOrKeep::Keep);
            finalized_waitpoint_trigger_handle.trigger();
        });

    let call = DeferredCall {
        sender_address: Address::from_str("AU1TyzwHarZMQSVJgxku8co7xjrRLnH74nFbNpoqNd98YhJkWgi")
            .unwrap(),
        target_slot,
        target_address: Address::from_str("AS12jc7fTsSKwQ9hSk97C3iMNgNT1XrrD6MjSJRJZ4NE53YgQ4kFV")
            .unwrap(),
        target_function: "toto".to_string(),
        parameters: vec![42, 42, 42, 42],
        coins: Amount::from_raw(100),
        max_gas: 1000000,
        fee: Amount::from_raw(1),
        cancelled: false,
    };

    let call_id =
        DeferredCallId::new(0, target_slot, 0, "trail_hash".to_string().as_bytes()).unwrap();
    let registry = DeferredCallRegistry::new(
        foreign_controllers.db.clone(),
        DeferredCallsConfig::default(),
    );

    let mut defer_reg_slot_changes = DeferredRegistrySlotChanges {
        calls: BTreeMap::new(),
        effective_slot_gas: massa_deferred_calls::DeferredRegistryGasChange::Set(500),
        base_fee: massa_deferred_calls::DeferredRegistryBaseFeeChange::Keep,
    };

    defer_reg_slot_changes.set_call(call_id.clone(), call.clone());

    let mut slot_changes = BTreeMap::default();
    slot_changes.insert(target_slot, defer_reg_slot_changes);

    let mut db_batch = DBBatch::default();

    registry.apply_changes_to_batch(
        DeferredCallRegistryChanges {
            slots_change: slot_changes,
            effective_total_gas: SetOrKeep::Set(2000),
            exec_stats: (0, 0, 0),
        },
        &mut db_batch,
    );

    foreign_controllers
        .db
        .write()
        .write_batch(db_batch, DBBatch::default(), Some(Slot::new(1, 0)));

    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        Some(registry),
    );

    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    let keypair = KeyPair::from_str(TEST_SK_2).unwrap();
    let block =
        ExecutionTestUniverse::create_block(&keypair, Slot::new(1, 0), vec![], vec![], vec![]);

    universe.send_and_finalize(&keypair, block, None);

    finalized_waitpoint.wait();

    // block 1,1
    universe.deploy_bytecode_block(
        &keypair,
        Slot::new(1, 1),
        include_bytes!("./wasm/deferred_call_exists.wasm"),
        include_bytes!("./wasm/deferred_call_exists.wasm"),
    );
    finalized_waitpoint.wait();
    let address_sc = universe.get_address_sc_deployed(Slot::new(1, 1));

    // block 1,2
    let operation = ExecutionTestUniverse::create_call_sc_operation(
        &KeyPair::from_str(TEST_SK_3).unwrap(),
        10000000,
        Amount::from_str("0.01").unwrap(),
        Amount::from_str("20").unwrap(),
        Address::from_str(&address_sc).unwrap(),
        String::from("exists"),
        call_id.to_string().as_bytes().to_vec(),
    )
    .unwrap();

    universe.call_sc_block(
        &KeyPair::from_str(TEST_SK_3).unwrap(),
        Slot {
            period: 1,
            thread: 2,
        },
        operation,
    );
    finalized_waitpoint.wait();
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            emitter_address: Some(Address::from_str(&address_sc).unwrap()),
            ..Default::default()
        });

    assert_eq!(events[1].data, "true");
}

#[test]
fn deferred_call_quote() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();

    selector_boilerplate(&mut foreign_controllers.selector_controller);

    let saved_bytecode = expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 1),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );

    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            assert!(changes.deferred_call_changes.effective_total_gas == SetOrKeep::Keep);
            finalized_waitpoint_trigger_handle.trigger();
        });

    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        None,
    );

    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    let keypair = KeyPair::from_str(TEST_SK_2).unwrap();
    let block =
        ExecutionTestUniverse::create_block(&keypair, Slot::new(1, 0), vec![], vec![], vec![]);

    universe.send_and_finalize(&keypair, block, None);

    finalized_waitpoint.wait();

    // block 1,1
    universe.deploy_bytecode_block(
        &keypair,
        Slot::new(1, 1),
        include_bytes!("./wasm/deferred_call_quote.wasm"),
        include_bytes!("./wasm/deferred_call_quote.wasm"),
    );
    finalized_waitpoint.wait();
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter::default());

    assert_eq!(events[0].data, "147100000");
}

/// Context
///
/// Functional test for local smart-contract execution
///
/// 1. a block is created with 2 ExecuteSC operations
///    it contains 1 local execution and 1 local call
///    both operation datastores have the bytecode of local_function.wasm
/// 2. store and set the block as final
/// 3. wait for execution
/// 4. retrieve events emitted by the initial an sub functions
/// 5. match event and call stack to make sure that executions were local
#[test]
fn local_execution() {
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 1),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );

    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);
    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/local_execution.wasm"),
        include_bytes!("./wasm/local_function.wasm"),
    );
    finalized_waitpoint.wait();

    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        Slot::new(1, 1),
        include_bytes!("./wasm/local_call.wasm"),
        include_bytes!("./wasm/local_function.wasm"),
    );
    finalized_waitpoint.wait();

    // retrieve events emitted by smart contracts
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            ..Default::default()
        });

    // match the events, check balance and call stack to make sure the executions were local
    assert!(events.len() == 8, "8 events were expected");
    assert_eq!(
        Amount::from_raw(events[1].data.parse().unwrap()),
        Amount::from_str("90").unwrap() // start (100) - fee (10)
    );
    assert_eq!(events[1].context.call_stack.len(), 1);
    assert_eq!(
        events[1].context.call_stack.back().unwrap(),
        &Address::from_public_key(&KeyPair::from_str(TEST_SK_1).unwrap().get_public_key())
    );
    assert_eq!(events[2].data, "one local execution completed");
    let amount = Amount::from_raw(events[5].data.parse().unwrap());
    assert_eq!(Amount::from_str("89.6713").unwrap(), amount);
    assert_eq!(events[5].context.call_stack.len(), 1);
    assert_eq!(
        events[1].context.call_stack.back().unwrap(),
        &Address::from_public_key(&KeyPair::from_str(TEST_SK_1).unwrap().get_public_key())
    );
    assert_eq!(events[6].data, "one local call completed");
}

/// Context
///
/// Functional test for sc deployment utility functions, `functionExists` and `callerHasWriteAccess`
///
/// 1. a block is created with one ExecuteSC operation containing
///    a deployment sc as bytecode to execute and a deployed sc as an op datastore entry
/// 2. store and set the block as final
/// 3. wait for execution
/// 4. retrieve events emitted by the initial an sub functions
/// 5. match events to make sure that `functionExists` and `callerHasWriteAccess` had the expected behavior
#[test]
fn sc_deployment() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    let saved_bytecode = expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);
    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/deploy_sc.wasm"),
        include_bytes!("./wasm/init_sc.wasm"),
    );
    finalized_waitpoint.wait();
    // retrieve events emitted by smart contracts
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            ..Default::default()
        });

    // match the events
    if events.len() != 3 {
        for (i, ev) in events.iter().enumerate() {
            eprintln!("ev {}: {}", i, ev);
        }
        panic!("3 events were expected");
    }
    assert_eq!(events[0].data, "sc created");
    assert_eq!(events[1].data, "constructor exists and will be called");
    assert_eq!(events[2].data, "constructor called by deployer");
}

/// # Context
///
/// Functional test for asynchronous messages sending and handling with a filter
///
/// 1. a block is created containing an `execute_sc` operation
/// 2. this operation deploy a smart contract and call his function `test`
/// 3. `test` generates an event and place a message to be triggered once again if `test2` datastore key of address `AS12DDxjqtBVshdQ4nLqYg6GwRddY5LzEC7bnatVxB5SFtpbCFj8E` is created/modify
/// 4. we set the created block as finalized so the message is actually sent
/// 5. We send a new operation with a smart contract that modify `test` datastore key and so doesn't trigger the message.
/// 6. We send a new operation with a smart contract that create `test2` datastore key and so trigger the message.
/// 7. once the execution period is over we stop the execution controller
/// 8. we retrieve the events emitted by smart contract
/// 9. `test` handler function should have emitted a second event
/// 10. we check if they are events
/// 11. if they are some, we verify that the data has the correct value
#[test]
fn send_and_receive_async_message_with_trigger() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 1),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 2),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_data_entry()
                .returning(move |_, _| None);
        });
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());
    // load bytecode
    // you can check the source code of the following wasm file in massa-unit-tests-src
    // TODO: Fix key opData in massa-unit-test-src to be standard with the others
    let mut datastore = BTreeMap::new();
    let key = unsafe {
        String::from("smart-contract")
            .encode_utf16()
            .collect::<Vec<u16>>()
            .align_to::<u8>()
            .1
            .to_vec()
    };
    datastore.insert(
        key,
        include_bytes!("./wasm/send_message_condition.wasm").to_vec(),
    );

    // create the block containing the smart contract execution operation
    let operation = ExecutionTestUniverse::create_execute_sc_operation(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        include_bytes!("./wasm/send_message_deploy_condition.wasm"),
        datastore,
    )
    .unwrap();
    universe.storage.store_operations(vec![operation.clone()]);
    let block = ExecutionTestUniverse::create_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        vec![operation],
        vec![],
        vec![],
    );
    universe.storage.store_block(block.clone());
    universe.send_and_finalize(&KeyPair::from_str(TEST_SK_1).unwrap(), block, None);
    finalized_waitpoint.wait();
    // retrieve events emitted by smart contracts
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            ..Default::default()
        });

    // match the events
    assert_eq!(events.len(), 2, "2 events were expected");
    assert_eq!(events[0].data, "Triggered");

    // load bytecode
    // you can check the source code of the following wasm file in massa-unit-tests-src
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        Slot::new(1, 1),
        include_bytes!("./wasm/send_message_wrong_trigger.wasm"),
        //unused in this case
        include_bytes!("./wasm/send_message_condition.wasm"),
    );
    finalized_waitpoint.wait();

    // retrieve events emitted by smart contracts (no new because we made the wrong trigger)
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            ..Default::default()
        });

    // match the events
    assert!(events.len() == 3, "3 events were expected");

    // load bytecode
    // you can check the source code of the following wasm file in massa-unit-tests-src
    // This line execute the smart contract that will modify the data entry and then trigger the SC.
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_3).unwrap(),
        Slot::new(1, 2),
        include_bytes!("./wasm/send_message_trigger.wasm"),
        //unused in this case
        include_bytes!("./wasm/send_message_condition.wasm"),
    );
    finalized_waitpoint.wait();

    // Pass few slots as candidate (no way for now to catch this in a mock)
    std::thread::sleep(Duration::from_millis(
        exec_cfg.t0.as_millis().checked_div(2).unwrap(),
    ));
    // retrieve events emitted by smart contracts
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            ..Default::default()
        });

    // match the events
    assert!(events.len() == 4, "4 events were expected");
}

#[test]
fn send_and_receive_transaction() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();

    // Set various addresses to test the execution's behavior
    let existing_user_recipient_address =
        Address::from_public_key(&KeyPair::generate(0).unwrap().get_public_key());
    let non_existing_user_recipient_address =
        Address::from_public_key(&KeyPair::generate(0).unwrap().get_public_key());
    let existing_sc_recipient_address =
        Address::from_str("AS1Bc3kZ6LhPLJvXV4vcVJLFRExRFbkPWD7rCg9aAdQ1NGzRwgnu").unwrap();
    let non_existing_sc_recipient_address =
        Address::from_str("AS1aEhosr1ebJJZ7cEMpSVKbY6xp1p4DdXabGb8fdkKKJ6WphGnR").unwrap();
    let non_existing_recipient_addresses = [
        non_existing_user_recipient_address,
        non_existing_sc_recipient_address,
    ];
    let recipient_addresses = vec![
        existing_user_recipient_address,
        existing_sc_recipient_address,
        non_existing_user_recipient_address,
        non_existing_sc_recipient_address,
    ];

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(move |address| {
                    if non_existing_recipient_addresses.contains(address) {
                        None
                    } else {
                        Some(Amount::from_str("100").unwrap())
                    }
                });
        });
    let finalized_waitpoint = WaitPoint::new();
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();

    selector_boilerplate(&mut foreign_controllers.selector_controller);
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            // 110 because 100 in the get_balance in the `final_state_boilerplate` and 10 from the transfer.
            assert_eq!(
                changes
                    .ledger_changes
                    .get_balance_or_else(&existing_user_recipient_address, || None),
                Some(Amount::from_str("110").unwrap())
            );
            // 9.999 because -0.001 for address creation and 10 from the transfer.
            assert_eq!(
                changes
                    .ledger_changes
                    .get_balance_or_else(&non_existing_user_recipient_address, || None),
                Some(Amount::from_str("9.999").unwrap())
            );
            // 110 because 100 in the get_balance in the `final_state_boilerplate` and 10 from the transfer.
            assert_eq!(
                changes
                    .ledger_changes
                    .get_balance_or_else(&existing_sc_recipient_address, || None),
                Some(Amount::from_str("110").unwrap())
            );
            // Cannot transfer coins to a non-existing smart contract
            assert_eq!(
                changes
                    .ledger_changes
                    .get_balance_or_else(&non_existing_sc_recipient_address, || None),
                None
            );
            // block rewards computation
            let total_rewards = exec_cfg
                .block_reward
                .saturating_add(Amount::from_str("20").unwrap()); // add 20 MAS for fees
            let rewards_for_block_creator = total_rewards
                .checked_div_u64(BLOCK_CREDIT_PART_COUNT)
                .expect("critical: total_rewards checked_div factor is 0")
                .saturating_mul_u64(3)
                .saturating_add(
                    total_rewards
                        .checked_rem_u64(BLOCK_CREDIT_PART_COUNT)
                        .expect("critical: total_rewards checked_rem factor is 0"),
                );
            // 100 initial balance, + block rewards - transferred amount (3*10) - fees (4*5)
            let sender_expected_balance = Amount::from_str("100")
                .unwrap()
                .saturating_add(rewards_for_block_creator)
                .saturating_sub(Amount::from_str("30").unwrap())
                .saturating_sub(Amount::from_str("20").unwrap());

            assert_eq!(
                changes.ledger_changes.get_balance_or_else(
                    &Address::from_public_key(
                        &KeyPair::from_str(TEST_SK_1).unwrap().get_public_key()
                    ),
                    || None
                ),
                Some(sender_expected_balance)
            );
            finalized_waitpoint_trigger_handle.trigger();
        });
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());
    // create the operations
    let mut operation_vec = Vec::new();
    for recipient_address in recipient_addresses {
        let operation = Operation::new_verifiable(
            Operation {
                fee: Amount::from_str("5").unwrap(),
                expire_period: 10,
                op: OperationType::Transaction {
                    recipient_address,
                    amount: Amount::from_str("10").unwrap(),
                },
            },
            OperationSerializer::new(),
            &KeyPair::from_str(TEST_SK_1).unwrap(),
            *CHAINID,
        )
        .unwrap();
        operation_vec.push(operation.clone());
    }

    // create the block containing the transaction operation
    universe.storage.store_operations(operation_vec.clone());
    let block = ExecutionTestUniverse::create_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        operation_vec,
        vec![],
        vec![],
    );
    // store the block in storage
    universe.send_and_finalize(&KeyPair::from_str(TEST_SK_1).unwrap(), block, None);
    finalized_waitpoint.wait();

    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            is_error: Some(true),
            ..Default::default()
        });
    // match the events
    println!("{:?}", events);
    assert!(events.len() == 1, "1 event was expected");
    assert!(events[0]
        .data
        .contains("cannot transfer coins to non-existing smart contract address"));
}

/// A version 1 key pair whose address is in thread 0
fn keypair_v1_in_thread_0() -> KeyPair {
    loop {
        let keypair = KeyPair::generate(1).unwrap();
        if Address::from_public_key(&keypair.get_public_key()).get_thread(THREAD_COUNT) == 0 {
            return keypair;
        }
    }
}

#[test]
fn public_key_registry() {
    // On-chain public key registry (see `massa_models::public_key_registry`): the public key
    // of an account is recorded by the first operation that carries it, the account pays the
    // storage from coins that the operation does not commit, and from then on an operation
    // that gives the key by a reference to the registry is executed.
    let exec_cfg = ExecutionConfig::default();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();

    let recipient_address =
        Address::from_public_key(&KeyPair::generate(0).unwrap().get_public_key());
    // records its key, then signs by reference
    let registering_keypair = keypair_v1_in_thread_0();
    let registering_public_key = registering_keypair.get_public_key();
    let registering_address = Address::from_public_key(&registering_public_key);
    // signs by reference and never recorded its key
    let unregistered_keypair = keypair_v1_in_thread_0();
    let unregistered_address = Address::from_public_key(&unregistered_keypair.get_public_key());
    // carries its key in an operation that commits its whole balance
    let all_in_keypair = keypair_v1_in_thread_0();
    let all_in_address = Address::from_public_key(&all_in_keypair.get_public_key());

    // every address exists with a balance of 100 (see `final_state_boilerplate`) and an empty
    // datastore
    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_entry_exists()
                .returning(move |_| true);
            ledger_controller
                .expect_get_data_entry()
                .returning(move |_, _| None);
        });
    let finalized_waitpoint = WaitPoint::new();
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();

    selector_boilerplate(&mut foreign_controllers.selector_controller);
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    // storage of the registry entry: its base size, its key and the bytes of the public key
    let registration_cost = exec_cfg
        .storage_costs_constants
        .ledger_cost_per_byte
        .checked_mul_u64(
            (LEDGER_ENTRY_DATASTORE_BASE_SIZE
                + PUBLIC_KEY_REGISTRY_DATASTORE_KEY.len()
                + registering_public_key.to_bytes().len()) as u64,
        )
        .unwrap();
    assert_eq!(registration_cost, Amount::from_str("0.1973").unwrap());
    let registering_public_key_clone = registering_public_key.clone();
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            let balance_of =
                |address: &Address| changes.ledger_changes.get_balance_or_else(address, || None);
            let registry_entry_of = |address: &Address| {
                changes.ledger_changes.get_data_entry_or_else(
                    address,
                    PUBLIC_KEY_REGISTRY_DATASTORE_KEY,
                    || None,
                )
            };

            // The key is recorded as its bytes. The account paid the storage once, and two
            // transfers of 10 with a fee of 1: the one that carries the key and the one that
            // gives it by reference.
            assert_eq!(
                registry_entry_of(&registering_address),
                Some(registering_public_key_clone.to_bytes())
            );
            assert_eq!(
                balance_of(&registering_address),
                Some(
                    Amount::from_str("100")
                        .unwrap()
                        .saturating_sub(registration_cost)
                        .saturating_sub(Amount::from_str("22").unwrap())
                )
            );

            // The operation by reference of an account without a recorded key is not
            // executed: nothing changes for that account, not even the fee.
            assert_eq!(registry_entry_of(&unregistered_address), None);
            assert_eq!(balance_of(&unregistered_address), None);

            // The operation that commits the whole balance is executed as it would be without
            // the registry: the key is not recorded, as the account cannot pay the storage on
            // top of it.
            assert_eq!(registry_entry_of(&all_in_address), None);
            assert_eq!(balance_of(&all_in_address), Some(Amount::zero()));

            // the recipient got the three executed transfers: 10 + 10 + 99
            assert_eq!(
                balance_of(&recipient_address),
                Some(Amount::from_str("219").unwrap())
            );
            finalized_waitpoint_trigger_handle.trigger();
        });
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());

    let transfer = |amount: &str| Operation {
        fee: Amount::from_str("1").unwrap(),
        expire_period: 10,
        op: OperationType::Transaction {
            recipient_address,
            amount: Amount::from_str(amount).unwrap(),
        },
    };
    let with_key = |keypair: &KeyPair, amount: &str| {
        Operation::new_verifiable(
            transfer(amount),
            OperationSerializer::new(),
            keypair,
            *CHAINID,
        )
        .unwrap()
    };
    let by_reference = |keypair: &KeyPair, amount: &str| {
        transfer(amount)
            .new_verifiable_by_registry_reference(OperationSerializer::new(), keypair, *CHAINID)
            .unwrap()
    };
    let operation_vec = vec![
        with_key(&registering_keypair, "10"),
        by_reference(&registering_keypair, "10"),
        by_reference(&unregistered_keypair, "10"),
        with_key(&all_in_keypair, "99"),
    ];
    // create the block containing the operations
    universe.storage.store_operations(operation_vec.clone());
    let block = ExecutionTestUniverse::create_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        operation_vec,
        vec![],
        vec![],
    );
    universe.send_and_finalize(&KeyPair::from_str(TEST_SK_1).unwrap(), block, None);
    finalized_waitpoint.wait();

    // no operation failed: one was not executed at all, the others succeeded
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            is_error: Some(true),
            ..Default::default()
        });
    assert!(events.is_empty(), "unexpected error events: {:?}", events);
}

#[test]
fn roll_buy() {
    // setup
    let exec_cfg = ExecutionConfig::default();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let finalized_waitpoint = WaitPoint::new();
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    let address = Address::from_public_key(&keypair.get_public_key());
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            assert_eq!(changes.pos_changes.roll_changes.len(), 1);
            // 100 base + 1 bought
            assert_eq!(changes.pos_changes.roll_changes.get(&address), Some(&101));

            // address has 100 coins before buying roll
            // -> (100 (balance) - 100 (roll price)) + 1.02 / 17 * 3 (block reward)
            let total_rewards = exec_cfg.block_reward;
            let rewards_for_block_creator = total_rewards
                .checked_div_u64(BLOCK_CREDIT_PART_COUNT)
                .expect("critical: total_rewards checked_div factor is 0")
                .saturating_mul_u64(3)
                .saturating_add(
                    total_rewards
                        .checked_rem_u64(BLOCK_CREDIT_PART_COUNT)
                        .expect("critical: total_rewards checked_rem factor is 0"),
                );
            assert_eq!(
                changes.ledger_changes.0.get(&address).unwrap(),
                &SetUpdateOrDelete::Update(LedgerEntryUpdate {
                    balance: SetOrKeep::Set(rewards_for_block_creator),
                    bytecode: SetOrKeep::Keep,
                    datastore: BTreeMap::new()
                })
            );

            finalized_waitpoint_trigger_handle.trigger();
        });
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());
    // create the operation
    let operation = Operation::new_verifiable(
        Operation {
            fee: Amount::zero(),
            expire_period: 10,
            op: OperationType::RollBuy { roll_count: 1 },
        },
        OperationSerializer::new(),
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        *CHAINID,
    )
    .unwrap();
    // create the block containing the roll buy operation
    universe.storage.store_operations(vec![operation.clone()]);
    let block = ExecutionTestUniverse::create_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        vec![operation],
        vec![],
        vec![],
    );
    // set our block as a final block so the purchase is processed
    universe.send_and_finalize(&KeyPair::from_str(TEST_SK_1).unwrap(), block, None);
    finalized_waitpoint.wait();
}

#[test]
fn roll_sell() {
    // setup
    let exec_cfg = ExecutionConfig {
        thread_count: 2,
        periods_per_cycle: 2,
        last_start_period: 2,
        max_miss_ratio: Ratio::new(1, 1),
        // Keep the wall-clock time cursor before genesis so that no candidate slot is executed
        // speculatively. Otherwise, as soon as slot (3, 1) (last slot of cycle 1) is reached in
        // time, its candidate execution settles cycle 1 production stats, which the mocked final
        // state never holds, and the execution thread panics.
        // Kept short: when the final block arrives together with the initial ones, it is only
        // executed at the next slot tick, i.e. once genesis is reached.
        genesis_timestamp: massa_time::MassaTime::now()
            .saturating_add(massa_time::MassaTime::from_millis(2_000)),
        ..Default::default()
    };
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    let finalized_waitpoint = WaitPoint::new();
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    let address = Address::from_public_key(&keypair.get_public_key());
    let (rolls_path, _) = get_initials();
    let mut batch = DBBatch::new();
    let initial_deferred_credits = Amount::from_str("100").unwrap();
    let mut pos_final_state = PoSFinalState::new(
        PoSConfig::default(),
        "",
        &rolls_path.into_temp_path().to_path_buf(),
        foreign_controllers.selector_controller.clone(),
        foreign_controllers.db.clone(),
    )
    .unwrap();
    pos_final_state.create_initial_cycle(&mut batch);
    pos_final_state.put_deferred_credits_entry(
        &Slot::new(1, 0),
        &address,
        &initial_deferred_credits,
        &mut batch,
    );

    foreign_controllers
        .db
        .write()
        .write_batch(batch, Default::default(), None);
    pos_final_state.recompute_pos_state_caches();
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        Some(pos_final_state),
        None,
    );
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(3, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            let amount = changes
                .ledger_changes
                .get_balance_or_else(&address, || None)
                .unwrap();
            // block rewards computation
            let total_rewards = exec_cfg.block_reward;
            let rewards_for_block_creator = total_rewards
                .checked_div_u64(BLOCK_CREDIT_PART_COUNT)
                .expect("critical: total_rewards checked_div factor is 0")
                .saturating_mul_u64(3)
                .saturating_add(
                    total_rewards
                        .checked_rem_u64(BLOCK_CREDIT_PART_COUNT)
                        .expect("critical: total_rewards checked_rem factor is 0"),
                );
            assert_eq!(
                amount,
                // 100 from the boilerplate
                Amount::from_mantissa_scale(100, 0)
                    .unwrap()
                    // + deferred credits set above
                    .saturating_add(initial_deferred_credits)
                    // + block rewards
                    .saturating_add(rewards_for_block_creator)
            );
            let deferred_credits = changes
                .pos_changes
                .deferred_credits
                .get_address_credits_for_slot(&address, &Slot::new(9, 1))
                .unwrap();
            assert_eq!(
                deferred_credits,
                Amount::from_mantissa_scale(1100, 0).unwrap()
            );
            finalized_waitpoint_trigger_handle.trigger();
        });
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());
    // create the operations
    let roll_sell_1 = 10;
    let roll_sell_2 = 1;

    // create operation 1
    let operation1 = Operation::new_verifiable(
        Operation {
            fee: Amount::zero(),
            expire_period: 10,
            op: OperationType::RollSell {
                roll_count: roll_sell_1,
            },
        },
        OperationSerializer::new(),
        &keypair,
        *CHAINID,
    )
    .unwrap();
    let operation2 = Operation::new_verifiable(
        Operation {
            fee: Amount::zero(),
            expire_period: 10,
            op: OperationType::RollSell {
                roll_count: roll_sell_2,
            },
        },
        OperationSerializer::new(),
        &keypair,
        *CHAINID,
    )
    .unwrap();
    // create the block containing the roll buy operation
    universe
        .storage
        .store_operations(vec![operation1.clone(), operation2.clone()]);
    let block = ExecutionTestUniverse::create_block(
        &keypair,
        Slot::new(3, 0),
        vec![operation1, operation2],
        vec![],
        vec![],
    );
    // set our block as a final block so the purchase is processed
    universe.send_and_finalize(&keypair, block, None);
    finalized_waitpoint.wait();
}

#[test]
fn auto_sell_on_missed_blocks() {
    // setup
    let exec_cfg = ExecutionConfig {
        thread_count: 2,
        periods_per_cycle: 2,
        max_miss_ratio: Ratio::new(0, 1),
        ..Default::default()
    };
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    let finalized_waitpoint = WaitPoint::new();
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    let address = Address::from_public_key(&keypair.get_public_key());
    let (rolls_path, _) = get_initials();
    let mut batch = DBBatch::new();
    let initial_deferred_credits = Amount::from_str("100").unwrap();
    let mut pos_final_state = PoSFinalState::new(
        PoSConfig {
            thread_count: 2,
            periods_per_cycle: 2,
            ..PoSConfig::default()
        },
        "",
        &rolls_path.into_temp_path().to_path_buf(),
        foreign_controllers.selector_controller.clone(),
        foreign_controllers.db.clone(),
    )
    .unwrap();
    pos_final_state.create_initial_cycle(&mut batch);
    pos_final_state.put_deferred_credits_entry(
        &Slot::new(1, 0),
        &address,
        &initial_deferred_credits,
        &mut batch,
    );

    pos_final_state.put_deferred_credits_entry(
        &Slot::new(7, 1),
        &address,
        &initial_deferred_credits,
        &mut batch,
    );

    let mut prod_stats = PreHashMap::default();
    prod_stats.insert(
        address,
        ProductionStats {
            block_success_count: 0,
            block_failure_count: 1,
        },
    );

    let rolls_cycle_0 = pos_final_state.get_all_roll_counts(0);
    let cycle_info_0 = CycleInfo::new(
        0,
        false,
        rolls_cycle_0.clone(),
        Default::default(),
        prod_stats.clone(),
    );
    pos_final_state.put_new_cycle_info(&cycle_info_0, &mut batch);

    foreign_controllers
        .db
        .write()
        .write_batch(batch, Default::default(), None);
    pos_final_state.recompute_pos_state_caches();

    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        Some(pos_final_state.clone()),
        None,
    );

    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, _changes, _| {});

    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .with(
            predicate::eq(Slot::new(1, 1)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            println!("changes: {:?}", changes);
            let deferred_credits = changes
                .pos_changes
                .deferred_credits
                .get_address_credits_for_slot(&address, &Slot::new(7, 1))
                .unwrap();
            assert_eq!(
                deferred_credits,
                Amount::from_mantissa_scale(10100, 0).unwrap()
            );
            finalized_waitpoint_trigger_handle.trigger();
        });

    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());

    let block =
        ExecutionTestUniverse::create_block(&keypair, Slot::new(1, 0), vec![], vec![], vec![]);
    // set our block as a final block so the purchase is processed
    universe.send_and_finalize(&keypair, block, None);
    let block =
        ExecutionTestUniverse::create_block(&keypair, Slot::new(1, 1), vec![], vec![], vec![]);
    universe.send_and_finalize(&keypair, block, None);
    finalized_waitpoint.wait();
}

#[test]
fn roll_slash() {
    // Try to sell 97 rolls (operation 1) then process a Denunciation (with config set to slash
    // 3 rolls)
    // Check for resulting roll & deferred credits & balance

    // setup the period duration
    // turn off roll selling on missed block opportunities
    // otherwise balance will be credited with those sold roll (and we need to check the balance for
    // if the deferred credits are reimbursed
    let exec_cfg = ExecutionConfig {
        periods_per_cycle: 2,
        thread_count: 2,
        last_start_period: 0,
        roll_count_to_slash_on_denunciation: 3, // Set to 3 to check if config is taken into account
        max_miss_ratio: Ratio::new(1, 1),
        ..Default::default()
    };
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    let address = Address::from_public_key(&keypair.get_public_key());
    let waitpoint = WaitPoint::new();
    let waitpoint_trigger_handle = waitpoint.get_trigger_handle();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    foreign_controllers
        .selector_controller
        .set_expectations(|selector_controller| {
            selector_controller
                .expect_get_selection()
                .returning(move |_| {
                    Ok(Selection {
                        endorsements: vec![address; ENDORSEMENT_COUNT as usize],
                        producer: address,
                    })
                });
        });
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .returning(move |_, changes, _| {
            let rolls = changes.pos_changes.roll_changes.get(&address).unwrap();
            // 97 sold and 3 slashed
            assert_eq!(rolls, &0);
            let deferred_credits = changes
                .pos_changes
                .deferred_credits
                .get_address_credits_for_slot(&address, &Slot::new(7, 1))
                .unwrap();
            // Only the 97 sold
            assert_eq!(
                deferred_credits,
                Amount::from_mantissa_scale(9700, 0).unwrap()
            );
            let balance = changes
                .ledger_changes
                .get_balance_or_else(&address, || None)
                .unwrap();

            // block rewards computation
            let total_rewards = exec_cfg
                .block_reward
                .saturating_add(Amount::from_str("150").unwrap()); //reward of the 3 slash (50%)
            let rewards_for_block_creator = total_rewards
                .checked_div_u64(BLOCK_CREDIT_PART_COUNT)
                .expect("critical: total_rewards checked_div factor is 0")
                .saturating_mul_u64(3)
                .saturating_add(
                    total_rewards
                        .checked_rem_u64(BLOCK_CREDIT_PART_COUNT)
                        .expect("critical: total_rewards checked_rem factor is 0"),
                );
            assert_eq!(
                balance,
                Amount::from_mantissa_scale(100, 0)
                    .unwrap()
                    .saturating_add(rewards_for_block_creator)
            );
            waitpoint_trigger_handle.trigger()
        });
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );

    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());

    // create operation 1
    let operation1 = Operation::new_verifiable(
        Operation {
            fee: Amount::zero(),
            expire_period: 6,
            op: OperationType::RollSell { roll_count: 97 },
        },
        OperationSerializer::new(),
        &keypair,
        *CHAINID,
    )
    .unwrap();

    // create a denunciation
    let (_slot, _keypair, s_endorsement_1, s_endorsement_2, _) =
        gen_endorsements_for_denunciation(Some(Slot::new(1, 0)), Some(keypair.clone()));
    let denunciation =
        Denunciation::try_from((&s_endorsement_1, &s_endorsement_2, *CHAINID)).unwrap();

    // create a denunciation (that will be ignored as it has been created at the last start period)
    let (_slot, _keypair, s_endorsement_1, s_endorsement_2, _) = gen_endorsements_for_denunciation(
        Some(Slot::new(exec_cfg.last_start_period, 4)),
        Some(keypair.clone()),
    );
    let denunciation_2 =
        Denunciation::try_from((&s_endorsement_1, &s_endorsement_2, *CHAINID)).unwrap();

    // create the block containing the roll buy operation
    universe.storage.store_operations(vec![operation1.clone()]);
    let block = ExecutionTestUniverse::create_block(
        &keypair,
        Slot::new(1, 0),
        vec![operation1],
        vec![],
        vec![denunciation, denunciation_2],
    );
    universe.send_and_finalize(&keypair, block, None);
    waitpoint.wait();
}

#[test]
fn roll_slash_2() {
    // Try to sell all rolls (operation 1) then process a Denunciation (with config set to slash
    // 4 rolls)
    // Check for resulting roll & deferred credits & balance

    // setup the period duration
    // turn off roll selling on missed block opportunities
    // otherwise balance will be credited with those sold roll (and we need to check the balance for
    // if the deferred credits are reimbursed
    let exec_cfg = ExecutionConfig {
        periods_per_cycle: 2,
        thread_count: 2,
        last_start_period: 0,
        roll_count_to_slash_on_denunciation: 4, // Set to 4 to check if config is taken into account
        max_miss_ratio: Ratio::new(1, 1),
        ..Default::default()
    };
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    let address = Address::from_public_key(&keypair.get_public_key());
    let waitpoint = WaitPoint::new();
    let waitpoint_trigger_handle = waitpoint.get_trigger_handle();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    foreign_controllers
        .selector_controller
        .set_expectations(|selector_controller| {
            selector_controller
                .expect_get_selection()
                .returning(move |_| {
                    Ok(Selection {
                        endorsements: vec![address; ENDORSEMENT_COUNT as usize],
                        producer: address,
                    })
                });
        });
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .returning(move |_, changes, _| {
            let rolls = changes.pos_changes.roll_changes.get(&address).unwrap();
            // 100 sold
            assert_eq!(rolls, &0);
            let deferred_credits = changes
                .pos_changes
                .deferred_credits
                .get_address_credits_for_slot(&address, &Slot::new(7, 1))
                .unwrap();
            // Only amount of 96 sold as 4 are slashed
            assert_eq!(
                deferred_credits,
                Amount::from_mantissa_scale(9600, 0).unwrap()
            );
            let balance = changes
                .ledger_changes
                .get_balance_or_else(&address, || None)
                .unwrap();
            // block rewards computation
            let total_rewards = exec_cfg
                .block_reward
                .saturating_add(Amount::from_str("200").unwrap()); //reward of the 4 slash (50%)
            let rewards_for_block_creator = total_rewards
                .checked_div_u64(BLOCK_CREDIT_PART_COUNT)
                .expect("critical: total_rewards checked_div factor is 0")
                .saturating_mul_u64(3)
                .saturating_add(
                    total_rewards
                        .checked_rem_u64(BLOCK_CREDIT_PART_COUNT)
                        .expect("critical: total_rewards checked_rem factor is 0"),
                );
            assert_eq!(
                balance,
                Amount::from_mantissa_scale(100, 0)
                    .unwrap()
                    .saturating_add(rewards_for_block_creator)
            );
            waitpoint_trigger_handle.trigger()
        });
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );

    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());

    // create operation 1
    let operation1 = Operation::new_verifiable(
        Operation {
            fee: Amount::zero(),
            expire_period: 6,
            op: OperationType::RollSell { roll_count: 100 },
        },
        OperationSerializer::new(),
        &keypair,
        *CHAINID,
    )
    .unwrap();

    // create a denunciation
    let (_slot, _keypair, s_endorsement_1, s_endorsement_2, _) =
        gen_endorsements_for_denunciation(Some(Slot::new(1, 0)), Some(keypair.clone()));
    let denunciation =
        Denunciation::try_from((&s_endorsement_1, &s_endorsement_2, *CHAINID)).unwrap();

    // create a denunciation (that will be ignored as it has been created at the last start period)
    let (_slot, _keypair, s_endorsement_1, s_endorsement_2, _) = gen_endorsements_for_denunciation(
        Some(Slot::new(exec_cfg.last_start_period, 4)),
        Some(keypair.clone()),
    );
    let denunciation_2 =
        Denunciation::try_from((&s_endorsement_1, &s_endorsement_2, *CHAINID)).unwrap();

    // create the block containing the roll buy operation
    universe.storage.store_operations(vec![operation1.clone()]);
    let block = ExecutionTestUniverse::create_block(
        &keypair,
        Slot::new(1, 0),
        vec![operation1],
        vec![],
        vec![denunciation, denunciation_2],
    );
    universe.send_and_finalize(&keypair, block, None);
    waitpoint.wait();
}

#[test]
fn sc_execution_error() {
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);
    // load bytecode
    // you can check the source code of the following wasm file in massa-unit-tests-src
    let bytecode = include_bytes!("./wasm/execution_error.wasm");
    // create the block containing the erroneous smart contract execution operation
    let operation =
        ExecutionTestUniverse::create_execute_sc_operation(&keypair, bytecode, BTreeMap::default())
            .unwrap();
    universe.storage.store_operations(vec![operation.clone()]);
    let block = ExecutionTestUniverse::create_block(
        &keypair,
        Slot::new(1, 0),
        vec![operation],
        vec![],
        vec![],
    );
    universe.send_and_finalize(&keypair, block, None);
    finalized_waitpoint.wait();
    // retrieve the event emitted by the execution error
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            is_error: Some(true),
            ..Default::default()
        });
    // match the events
    assert!(!events.is_empty(), "2 events were expected");
    assert_eq!(events[0].data, "event generated before the sc failure");
    assert!(events[1].data.contains("massa_execution_error"));
    assert!(events[1]
        .data
        .contains("runtime error when executing operation"));
    assert!(events[1].data.contains("address parsing error"));
}

#[test]
fn sc_datastore() {
    // setup the period duration and the maximum gas for asynchronous messages execution
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    let saved_bytecode = expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);
    // load bytecode
    // you can check the source code of the following wasm file in massa-unit-tests-src
    let bytecode = include_bytes!("./wasm/datastore.wasm");
    let datastore = BTreeMap::from([(vec![65, 66], vec![255]), (vec![9], vec![10, 11])]);

    // create the block containing the erroneous smart contract execution operation
    let operation =
        ExecutionTestUniverse::create_execute_sc_operation(&keypair, bytecode, datastore).unwrap();
    universe.storage.store_operations(vec![operation.clone()]);
    let block = ExecutionTestUniverse::create_block(
        &keypair,
        Slot::new(1, 0),
        vec![operation],
        vec![],
        vec![],
    );
    universe.send_and_finalize(&keypair, block, None);
    finalized_waitpoint.wait();
    // retrieve the event emitted by the execution error
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter::default());

    // match the events
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].data, "keys: 9,65,66");
    assert_eq!(events[1].data, "has_key_1: true - has_key_2: false");
    assert_eq!(events[2].data, "data key 1: 255 - data key 3: 10,11");
}

#[test]
fn set_bytecode_error() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    let saved_bytecode = expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);
    // load bytecodes
    // you can check the source code of the following wasm file in massa-unit-tests-src
    let bytecode = include_bytes!("./wasm/set_bytecode_fail.wasm");
    let datastore_bytecode = include_bytes!("./wasm/smart-contract.wasm").to_vec();
    let mut datastore = BTreeMap::new();
    datastore.insert(b"smart-contract".to_vec(), datastore_bytecode);

    // create the block containing the erroneous smart contract execution operation
    let operation =
        ExecutionTestUniverse::create_execute_sc_operation(&keypair, bytecode, datastore).unwrap();
    universe.storage.store_operations(vec![operation.clone()]);
    let block = ExecutionTestUniverse::create_block(
        &keypair,
        Slot::new(1, 0),
        vec![operation],
        vec![],
        vec![],
    );
    universe.send_and_finalize(&keypair, block, None);
    finalized_waitpoint.wait();
    // retrieve the event emitted by the execution error
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter::default());
    // match the events
    assert!(!events.is_empty(), "One event was expected");
    assert!(events[0].data.contains("massa_execution_error"));
    assert!(events[0]
        .data
        .contains("runtime error when executing operation"));
    assert!(events[0].data.contains("can't set the bytecode of address"));
}

#[test]
fn datastore_manipulations() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    let addr = Address::from_public_key(&keypair.get_public_key());
    let key_a: Vec<u8> = [1, 0, 4, 255].to_vec();
    let key_a_str: String = key_a
        .iter()
        .map(|b| format!("{}", b))
        .collect::<Vec<String>>()
        .join(",");

    let key_b: Vec<u8> = [2, 0, 254, 255].to_vec();
    let key_b_str: String = key_b
        .iter()
        .map(|b| format!("{}", b))
        .collect::<Vec<String>>()
        .join(",");
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_data_entry()
                .returning(move |_, _| None);
            ledger_controller
                .expect_get_datastore_keys()
                .returning(move |_, _, _, _, _| None);
            ledger_controller
                .expect_get_bytecode()
                .returning(move |_| None);
        });
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    foreign_controllers
        .final_state
        .write()
        .expect_get_fingerprint()
        .returning(move || Hash::compute_from(b""));
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            let key_len = (key_a.len() + key_b.len()) as u64;
            let value_len = ([21, 0, 49].len() + [5, 12, 241].len()) as u64;
            let amount = changes
                .ledger_changes
                .get_balance_or_else(&addr, || None)
                .unwrap();
            // block rewards computation
            let total_rewards = exec_cfg
                .block_reward
                .saturating_add(Amount::from_str("10").unwrap()); // 10 MAS for fees
            let rewards_for_block_creator = total_rewards
                .checked_div_u64(BLOCK_CREDIT_PART_COUNT)
                .expect("critical: total_rewards checked_div factor is 0")
                .saturating_mul_u64(3)
                .saturating_add(
                    total_rewards
                        .checked_rem_u64(BLOCK_CREDIT_PART_COUNT)
                        .expect("critical: total_rewards checked_rem factor is 0"),
                );
            assert_eq!(
                amount,
                // Base from the boilerplate
                Amount::from_str("100")
                    .unwrap()
                    .saturating_sub(Amount::const_init(10, 0))
                    .saturating_add(rewards_for_block_creator)
                    // Storage cost base
                    .saturating_sub(
                        exec_cfg
                            .storage_costs_constants
                            .ledger_cost_per_byte
                            .saturating_mul_u64(2 * LEDGER_ENTRY_DATASTORE_BASE_SIZE as u64)
                    )
                    // Storage cost key
                    .saturating_sub(
                        exec_cfg
                            .storage_costs_constants
                            .ledger_cost_per_byte
                            .saturating_mul_u64(key_len)
                    )
                    // Storage cost value
                    .saturating_sub(
                        exec_cfg
                            .storage_costs_constants
                            .ledger_cost_per_byte
                            .saturating_mul_u64(value_len)
                    )
            );
            finalized_waitpoint_trigger_handle.trigger();
        });
    foreign_controllers
        .final_state
        .write()
        .expect_get_ops_exec_status()
        .returning(move |_| vec![Some(true)]);
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());
    // load bytecode
    // you can check the source code of the following wasm file in massa-unit-tests-src
    let bytecode = include_bytes!("./wasm/datastore_manipulations.wasm");
    // create the block containing the erroneous smart contract execution operation
    let operation =
        ExecutionTestUniverse::create_execute_sc_operation(&keypair, bytecode, BTreeMap::default())
            .unwrap();
    universe.storage.store_operations(vec![operation.clone()]);
    let block = ExecutionTestUniverse::create_block(
        &keypair,
        Slot::new(1, 0),
        vec![operation.clone()],
        vec![],
        vec![],
    );
    universe.send_and_finalize(&keypair, block, None);
    finalized_waitpoint.wait();

    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter::default());
    // match the events
    assert_eq!(events.len(), 4, "Got {} events, expected 4", events.len());

    assert!(
        events[0].data.contains(&format!("keys: {}", key_a_str)),
        "{:?}",
        events[0].data
    );
    assert!(
        events[1].data.contains(&format!("keys2: {}", key_a_str)),
        "{:?}",
        events[1].data
    );
    assert!(
        events[2].data.contains(&format!("keys_f: {}", key_b_str)),
        "{:?}",
        events[2].data
    );
    assert!(
        events[3].data.contains(&format!("keys2_f: {}", key_a_str)),
        "{:?}",
        events[3].data
    );

    let key_a: Vec<u8> = [1, 0, 4, 255].to_vec();

    universe
        .module_controller
        .query_state(ExecutionQueryRequest {
            requests: vec![
                ExecutionQueryRequestItem::AddressExistsCandidate(addr),
                ExecutionQueryRequestItem::AddressExistsFinal(addr),
                ExecutionQueryRequestItem::AddressBalanceCandidate(addr),
                ExecutionQueryRequestItem::AddressBalanceFinal(addr),
                ExecutionQueryRequestItem::AddressBytecodeCandidate(addr),
                ExecutionQueryRequestItem::AddressBytecodeFinal(addr),
                ExecutionQueryRequestItem::AddressDatastoreKeysCandidate {
                    address: addr,
                    prefix: vec![],
                    start_key: std::ops::Bound::Unbounded,
                    end_key: std::ops::Bound::Unbounded,
                    count: None,
                },
                ExecutionQueryRequestItem::AddressDatastoreKeysFinal {
                    address: addr,
                    prefix: vec![],
                    start_key: std::ops::Bound::Unbounded,
                    end_key: std::ops::Bound::Unbounded,
                    count: None,
                },
                ExecutionQueryRequestItem::AddressDatastoreValueCandidate {
                    addr,
                    key: key_a.clone(),
                },
                ExecutionQueryRequestItem::AddressDatastoreValueFinal {
                    addr,
                    key: key_a.clone(),
                },
                ExecutionQueryRequestItem::OpExecutionStatusCandidate(operation.id),
                ExecutionQueryRequestItem::OpExecutionStatusFinal(operation.id),
                ExecutionQueryRequestItem::AddressRollsCandidate(addr),
                ExecutionQueryRequestItem::AddressRollsFinal(addr),
                ExecutionQueryRequestItem::AddressDeferredCreditsCandidate(addr),
                ExecutionQueryRequestItem::AddressDeferredCreditsFinal(addr),
                ExecutionQueryRequestItem::CycleInfos {
                    cycle: 0,
                    restrict_to_addresses: None,
                },
                ExecutionQueryRequestItem::Events(EventFilter::default()),
            ],
            max_response_size: usize::MAX,
            max_event_count: None,
            query_state_deadline_ms: None,
        });
    // Just checking that is works no asserts for now
    universe
        .module_controller
        .get_addresses_infos(&[addr], std::ops::Bound::Unbounded, None);
}

/// This test checks causes a history rewrite in slot sequencing and ensures that emitted events match
#[test]
fn events_from_switching_blockclique() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let finalized_waitpoint2 = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        None,
        finalized_waitpoint2.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 1),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    // create blockclique block at slot (1,1)
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_2).unwrap(),
        Slot::new(1, 1),
        include_bytes!("./wasm/event_test.wasm"),
        //unused in this case
        include_bytes!("./wasm/event_test.wasm"),
    );

    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/event_test.wasm"),
        //unused in this case
        include_bytes!("./wasm/event_test.wasm"),
    );
    finalized_waitpoint2.wait();
    finalized_waitpoint.wait();
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter::default());
    assert_eq!(events.len(), 2, "wrong event count");
    assert_eq!(events[0].context.slot, Slot::new(1, 0), "Wrong event slot");
    assert_eq!(events[1].context.slot, Slot::new(1, 1), "Wrong event slot");
}

#[test]
fn not_enough_instance_gas() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    // load bytecode
    // you can check the source code of the following wasm file in massa-unit-tests-src
    let bytecode = include_bytes!("./wasm/datastore_manipulations.wasm");
    // create the block containing the operation
    let operation = Operation::new_verifiable(
        Operation {
            fee: Amount::const_init(10, 0),
            expire_period: 10,
            op: OperationType::ExecuteSC {
                max_coins: Amount::const_init(0, 0),
                data: bytecode.to_vec(),
                max_gas: 0,
                datastore: BTreeMap::default(),
            },
        },
        OperationSerializer::new(),
        &keypair,
        *CHAINID,
    )
    .unwrap();
    universe.storage.store_operations(vec![operation.clone()]);
    let block = ExecutionTestUniverse::create_block(
        &keypair,
        Slot::new(1, 0),
        vec![operation],
        vec![],
        vec![],
    );
    // store the block in storage
    universe.storage.store_block(block.clone());
    universe.send_and_finalize(&keypair, block, None);
    finalized_waitpoint.wait();
    // assert events
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter::default());
    assert!(events[0]
        .data
        .contains("is lower than the base instance creation gas"));
}

#[test]
fn sc_builtins() {
    // setup execution config
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);
    universe.deploy_bytecode_block(
        &keypair,
        Slot::new(1, 0),
        include_bytes!("./wasm/use_builtins.wasm"),
        //unused
        include_bytes!("./wasm/use_builtins.wasm"),
    );
    finalized_waitpoint.wait();
    // retrieve the event emitted by the execution error
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter::default());
    // match the events
    assert!(!events.is_empty(), "One event was expected");
    assert!(events[0].data.contains("massa_execution_error"));
    assert!(events[0]
        .data
        .contains("runtime error when executing operation"));
    assert!(events[0]
        .data
        .contains("abort with date and rnd at use_builtins.ts:0 col: 0"));
}

#[test]
fn validate_address() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);
    universe.deploy_bytecode_block(
        &keypair,
        Slot::new(1, 0),
        include_bytes!("./wasm/validate_address.wasm"),
        //unused
        include_bytes!("./wasm/use_builtins.wasm"),
    );
    finalized_waitpoint.wait();
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter::default());
    // match the events
    assert_eq!(events.len(), 2);
    assert!(
        events[0].data.ends_with("true"),
        "Expected 'true': {:?}",
        events[0].data
    );
    assert!(
        events[1].data.ends_with("false"),
        "Expected 'false': {:?}",
        events[1].data
    );
}

#[test]
fn test_rewards() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let finalized_waitpoint = WaitPoint::new();
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();
    let finalized_waitpoint_trigger_handle_2 = finalized_waitpoint.get_trigger_handle();
    let endorsement_producer = KeyPair::generate(0).unwrap();
    let endorsement_producer_address =
        Address::from_public_key(&endorsement_producer.get_public_key());
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    let keypair_address = Address::from_public_key(&keypair.get_public_key());
    let keypair2 = KeyPair::from_str(TEST_SK_2).unwrap();
    let keypair2_address = Address::from_public_key(&keypair2.get_public_key());
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            let block_credits = exec_cfg.block_reward;
            let block_credit_part = block_credits
                .checked_div_u64(BLOCK_CREDIT_PART_COUNT)
                .expect("critical: block_credits checked_div factor is 0");
            let remainder = block_credits
                .checked_rem_u64(BLOCK_CREDIT_PART_COUNT)
                .expect("critical: block_credits checked_rem factor is 0");

            let first_block_reward_for_block_creator = block_credit_part
                .saturating_mul_u64(3)
                .saturating_add(remainder) // base reward
                .saturating_add(block_credit_part.saturating_mul_u64(2)); // 2 endorsements included
            let first_block_reward_for_endorsement_producer_address =
                block_credit_part.saturating_mul_u64(2); // produced 2 endorsements that were included in the block

            assert_eq!(
                changes
                    .ledger_changes
                    .get_balance_or_else(&keypair_address, || None),
                // Reward + 100 base from boilerplate
                Some(
                    first_block_reward_for_block_creator
                        .saturating_add(Amount::from_mantissa_scale(100, 0).unwrap())
                )
            );

            assert_eq!(
                changes
                    .ledger_changes
                    .get_balance_or_else(&endorsement_producer_address, || None),
                // Reward + 100 base from boilerplate
                Some(
                    first_block_reward_for_endorsement_producer_address
                        .saturating_add(Amount::from_mantissa_scale(100, 0).unwrap())
                )
            );
            finalized_waitpoint_trigger_handle.trigger();
        });

    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 1)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            let block_credits = exec_cfg.block_reward;
            let block_credit_part = block_credits
                .checked_div_u64(BLOCK_CREDIT_PART_COUNT)
                .expect("critical: block_credits checked_div factor is 0");
            let remainder = block_credits
                .checked_rem_u64(BLOCK_CREDIT_PART_COUNT)
                .expect("critical: block_credits checked_rem factor is 0");

            let second_block_reward_for_block_creator = block_credit_part
                .saturating_mul_u64(3)
                .saturating_add(remainder) // base reward
                .saturating_add(block_credit_part.saturating_mul_u64(ENDORSEMENT_COUNT as u64)); // ENDORSEMENT_COUNT endorsements included
            let second_block_reward_for_endorsement_producer_address =
                block_credit_part.saturating_mul_u64(ENDORSEMENT_COUNT as u64); // produced ENDORSEMENT_COUNT endorsements that were included in the block

            assert_eq!(
                changes
                    .ledger_changes
                    .get_balance_or_else(&keypair2_address, || None),
                // Reward + 100 base from boilerplate
                Some(
                    second_block_reward_for_block_creator
                        .saturating_add(Amount::from_mantissa_scale(100, 0).unwrap())
                )
            );

            assert_eq!(
                changes
                    .ledger_changes
                    .get_balance_or_else(&endorsement_producer_address, || None),
                // Reward + 100 base from boilerplate
                Some(
                    second_block_reward_for_endorsement_producer_address
                        .saturating_add(Amount::from_mantissa_scale(100, 0).unwrap())
                )
            );

            finalized_waitpoint_trigger_handle_2.trigger();
        });
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());

    // First block
    let mut endorsements = vec![];
    for i in 0..ENDORSEMENT_COUNT {
        if i == 0 || i == 1 {
            endorsements.push(ExecutionTestUniverse::create_endorsement(
                &endorsement_producer,
                Slot::new(1, 0),
            ));
        }
    }
    let block = ExecutionTestUniverse::create_block(
        &keypair,
        Slot::new(1, 0),
        vec![],
        endorsements,
        vec![],
    );
    universe.send_and_finalize(&keypair, block, Some(GENESIS_KEY.clone()));
    finalized_waitpoint.wait();

    // Second block
    let block = ExecutionTestUniverse::create_block(
        &keypair2,
        Slot::new(1, 1),
        vec![],
        vec![
            ExecutionTestUniverse::create_endorsement(&endorsement_producer, Slot::new(1, 1));
            ENDORSEMENT_COUNT as usize
        ],
        vec![],
    );
    universe.send_and_finalize(&keypair, block, None);
    finalized_waitpoint.wait();
}

#[test]
fn chain_id() {
    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);
    universe.deploy_bytecode_block(
        &keypair,
        Slot::new(1, 0),
        include_bytes!("./wasm/chain_id.wasm"),
        //unused
        include_bytes!("./wasm/chain_id.wasm"),
    );
    finalized_waitpoint.wait();
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter::default());
    // match the events
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data, format!("Chain id: {}", *CHAINID));
}
#[test]
fn send_and_receive_async_message_with_reset() {
    // Deploy a receive_message SC, send a message to it but reset this deployed SC right after
    // This is a TU for an edge case (not sure if this can happen in a real scenario)

    let exec_cfg = ExecutionConfig::default();
    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    // TODO: add some context for this override
    foreign_controllers
        .selector_controller
        .set_expectations(|selector_controller| {
            selector_controller
                .expect_get_producer()
                .returning(move |_| {
                    Ok(Address::from_public_key(
                        &KeyPair::from_str(TEST_SK_2).unwrap().get_public_key(),
                    ))
                });
        });

    foreign_controllers
        .ledger_controller
        .set_expectations(|ledger_controller| {
            ledger_controller
                .expect_get_balance()
                .returning(|_| Some(Amount::from_str("200").unwrap()));

            ledger_controller
                .expect_entry_exists()
                .times(2)
                .returning(move |_| false);

            ledger_controller
                .expect_entry_exists()
                .returning(move |_| true);
        });
    let saved_bytecode = Arc::new(RwLock::new(None));
    // let saved_bytecode_edit = saved_bytecode.clone();
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();

    let destination = match *CHAINID {
        77 => Address::from_str("AS122j8hJaBQtoJXqaZSRbhRBD2GXEWAqdTgsBFJ47rxWNQPwa1fe").unwrap(),
        77658366 => {
            Address::from_str("AS12DSPbsNvvdP1ScCivmKpbQfcJJ3tCQFkNb8ewkRuNjsgoL2AeQ").unwrap()
        }
        77658377 => {
            Address::from_str("AS122XQ7R3V2XaHZf1QoFCofBumyr81dE6dLX7rRRT4WBT1d8y6pE").unwrap()
        }
        _ => panic!("CHAINID not supported"),
    };

    // Expected message from SC: send_message.ts (see massa unit tests src repo)
    let addr_sender =
        Address::from_str("AU1TyzwHarZMQSVJgxku8co7xjrRLnH74nFbNpoqNd98YhJkWgi").unwrap();
    let message = AsyncMessage {
        emission_slot: Slot {
            period: 1,
            thread: 0,
        },
        emission_index: 0,
        sender: addr_sender,
        // Note: generated address (from send_message.ts createSC call)
        //       this can changes when modification to the final state are done (see create_new_sc_address function)
        destination,
        function: String::from("receive"),
        // value from SC: send_message.ts
        max_gas: 3000000,
        fee: Amount::from_raw(1),
        coins: Amount::from_raw(100),
        validity_start: Slot {
            period: 1,
            thread: 1,
        },
        validity_end: Slot {
            period: 20,
            thread: 20,
        },
        function_params: vec![42, 42, 42, 42],
        trigger: None,
        can_be_executed: true,
    };
    let message_cloned = message.clone();
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            assert_eq!(changes.async_pool_changes.0.len(), 1);
            assert_eq!(
                changes.async_pool_changes.0.first_key_value().unwrap().1,
                &massa_models::types::SetUpdateOrDelete::Set(message_cloned.clone())
            );
            assert_eq!(
                changes.async_pool_changes.0.first_key_value().unwrap().0,
                &message_cloned.compute_id()
            );

            finalized_waitpoint_trigger_handle.trigger();
        });

    let finalized_waitpoint_trigger_handle2 = finalized_waitpoint.get_trigger_handle();
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 1)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            match changes.async_pool_changes.0.first_key_value().unwrap().1 {
                SetUpdateOrDelete::Delete => {
                    // msg was deleted
                }
                _ => panic!("wrong change type"),
            }

            finalized_waitpoint_trigger_handle2.trigger();
        });

    let mut async_pool = AsyncPool::new(AsyncPoolConfig::default(), foreign_controllers.db.clone());
    let mut changes = BTreeMap::default();
    changes.insert(
        (
            Reverse(Ratio::new(1, 100000)),
            Slot {
                period: 1,
                thread: 0,
            },
            0,
        ),
        massa_models::types::SetUpdateOrDelete::Set(message),
    );
    let mut db_batch = DBBatch::default();
    async_pool.apply_changes_to_batch(&AsyncPoolChanges(changes), &mut db_batch);
    foreign_controllers
        .db
        .write()
        .write_batch(db_batch, DBBatch::default(), Some(Slot::new(1, 0)));
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        Some(saved_bytecode),
        Some(async_pool),
        None,
        None,
    );
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());

    // load bytecodes
    universe.deploy_bytecode_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        Slot::new(1, 0),
        include_bytes!("./wasm/send_message_then_reset_bytecode.wasm"),
        include_bytes!("./wasm/receive_message.wasm"),
    );
    finalized_waitpoint.wait();

    let keypair = KeyPair::from_str(TEST_SK_2).unwrap();
    let block =
        ExecutionTestUniverse::create_block(&keypair, Slot::new(1, 1), vec![], vec![], vec![]);

    universe.send_and_finalize(&keypair, block, None);
    finalized_waitpoint.wait();
    // retrieve events emitted by smart contracts
    let events = universe
        .module_controller
        .get_filtered_sc_output_event(EventFilter {
            start: Some(Slot::new(1, 1)),
            end: Some(Slot::new(20, 1)),
            ..Default::default()
        });
    // match the events
    assert!(events.len() == 1, "One event was expected");
    // bytecode for SC receive message has been reset so we expect the following message:
    assert!(events[0].data.contains("no target bytecode found"));
}

#[cfg(feature = "execution-trace")]
#[test]
fn execution_trace_transfers_are_bound_to_event() {
    // A Transaction operation produces a transfer. This test checks that the
    // transfer travels *inside* the broadcast trace event, bound to the same
    // execution instance as the abi call stacks, rather than being fetched
    // separately from a mutable slot-keyed cache that a re-execution of the same
    // slot could overwrite (which used to allow a hybrid response mixing an old
    // trace with newer transfers).
    let mut exec_cfg = ExecutionConfig::default();
    // Make sure broadcast is enabled as we need it for this test
    exec_cfg.broadcast_enabled = true;

    let finalized_waitpoint = WaitPoint::new();
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, _, _| {
            finalized_waitpoint_trigger_handle.trigger();
        });

    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);

    // build a transaction that transfers coins (this is what populates the
    // per-slot transfers)
    let sender_keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    let sender_address = Address::from_public_key(&sender_keypair.get_public_key());
    let recipient_address =
        Address::from_public_key(&KeyPair::generate(0).unwrap().get_public_key());
    let amount = Amount::from_str("10").unwrap();
    let operation = Operation::new_verifiable(
        Operation {
            fee: Amount::from_str("5").unwrap(),
            expire_period: 10,
            op: OperationType::Transaction {
                recipient_address,
                amount,
            },
        },
        OperationSerializer::new(),
        &sender_keypair,
        *CHAINID,
    )
    .unwrap();
    let op_id = operation.id;

    universe.storage.store_operations(vec![operation.clone()]);
    let block = ExecutionTestUniverse::create_block(
        &sender_keypair,
        Slot::new(1, 0),
        vec![operation],
        vec![],
        vec![],
    );
    universe.send_and_finalize(&sender_keypair, block, None);
    finalized_waitpoint.wait();

    // read the finalized broadcast trace event for our slot and assert the
    // transfer is carried by the event itself
    let mut receiver = universe.broadcast_traces_channel_receiver.take().unwrap();
    let join_handle = thread::spawn(move || loop {
        if let Ok((slot_trace, transfers, is_final)) = receiver.blocking_recv() {
            if is_final && slot_trace.slot == Slot::new(1, 0) {
                return (slot_trace, transfers);
            }
        }
    });
    let (_slot_trace, transfers) = join_handle.join().expect("Nothing received from thread");

    assert_eq!(
        transfers.len(),
        1,
        "the transaction transfer must travel inside the trace event"
    );
    let transfer = &transfers[0];
    assert_eq!(transfer.op_id, op_id);
    assert_eq!(transfer.from, sender_address);
    assert_eq!(transfer.to, recipient_address);
    assert_eq!(transfer.amount, amount);
}

#[cfg(feature = "execution-trace")]
#[test]
fn execution_trace() {
    // setup the period duration
    let mut exec_cfg = ExecutionConfig::default();
    // Make sure broadcast is enabled as we need it for this test
    exec_cfg.broadcast_enabled = true;

    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );

    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);
    universe.deploy_bytecode_block(
        &keypair,
        Slot::new(1, 0),
        include_bytes!("./wasm/execution_trace.wasm"),
        //unused
        include_bytes!("./wasm/execution_trace.wasm"),
    );
    finalized_waitpoint.wait();

    let mut receiver = universe.broadcast_traces_channel_receiver.take().unwrap();
    let join_handle = thread::spawn(move || loop {
        if let Ok(exec_traces) = receiver.blocking_recv() {
            if exec_traces.2 == true {
                return Ok::<
                    (
                        massa_execution_exports::SlotAbiCallStack,
                        Vec<massa_execution_exports::types_trace_info::Transfer>,
                        bool,
                    ),
                    tokio::sync::broadcast::error::RecvError,
                >(exec_traces);
            }
        }
    });
    let broadcast_result_ = join_handle.join().expect("Nothing received from thread");
    let (broadcast_result, _, _) = broadcast_result_.unwrap();

    let abi_name_1 = "assembly_script_generate_event";
    let traces_1: Vec<(OperationId, Vec<AbiTrace>)> = broadcast_result
        .operation_call_stacks
        .iter()
        .filter_map(|(k, v)| {
            Some((
                k.clone(),
                v.iter()
                    .filter(|t| t.name == abi_name_1)
                    .cloned()
                    .collect::<Vec<AbiTrace>>(),
            ))
        })
        .collect();

    assert_eq!(traces_1.len(), 1); // Only one op
    assert_eq!(traces_1.first().unwrap().1.len(), 2);
    assert_eq!(
        traces_1.first().unwrap().1.first().unwrap().name,
        abi_name_1
    );

    let abi_name_2 = "assembly_script_transfer_coins";
    let traces_2: Vec<(OperationId, Vec<AbiTrace>)> = broadcast_result
        .operation_call_stacks
        .iter()
        .filter_map(|(k, v)| {
            Some((
                k.clone(),
                v.iter()
                    .filter(|t| t.name == abi_name_2)
                    .cloned()
                    .collect::<Vec<AbiTrace>>(),
            ))
        })
        .collect();

    assert_eq!(traces_2.len(), 1); // Only one op
    assert_eq!(traces_2.first().unwrap().1.len(), 1); // Only one transfer_coins
    assert_eq!(
        traces_2.first().unwrap().1.first().unwrap().name,
        abi_name_2
    );
    // println!(
    //     "params: {:?}",
    //     traces_2.first().unwrap().1.first().unwrap().parameters
    // );
    assert_eq!(
        traces_2.first().unwrap().1.first().unwrap().parameters,
        vec![
            SCRuntimeAbiTraceValue {
                name: "from_address".to_string(),
                value: SCRuntimeAbiTraceType::String(
                    "AU1TyzwHarZMQSVJgxku8co7xjrRLnH74nFbNpoqNd98YhJkWgi".to_string()
                ),
            },
            SCRuntimeAbiTraceValue {
                name: "to_address".to_string(),
                value: SCRuntimeAbiTraceType::String(
                    "AU12o4xrpyL6mobLpuoJevPRbHXnJJRUJC5FyDwjQdhuxcPoTwz3h".to_string()
                ),
            },
            SCRuntimeAbiTraceValue {
                name: "raw_amount".to_string(),
                value: SCRuntimeAbiTraceType::U64(2000)
            }
        ]
    );
}

#[cfg(feature = "execution-trace")]
#[test]
fn execution_trace_nested() {
    // setup the period duration
    let mut exec_cfg = ExecutionConfig::default();
    // Make sure broadcast is enabled as we need it for this test
    exec_cfg.broadcast_enabled = true;

    let finalized_waitpoint = WaitPoint::new();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let keypair = KeyPair::from_str(TEST_SK_1).unwrap();
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    expect_finalize_deploy_and_call_blocks(
        Slot::new(1, 0),
        None,
        finalized_waitpoint.get_trigger_handle(),
        &mut foreign_controllers.final_state,
    );
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );

    // let rt = tokio::runtime::Runtime::new().unwrap();

    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg);
    universe.deploy_bytecode_block(
        &keypair,
        Slot::new(1, 0),
        include_bytes!("./wasm/et_deploy_sc.wasm"),
        include_bytes!("./wasm/et_init_sc.wasm"),
    );
    finalized_waitpoint.wait();

    let mut receiver = universe.broadcast_traces_channel_receiver.take().unwrap();
    let join_handle = thread::spawn(move || {
        // Execution Output
        loop {
            if let Ok(exec_traces) = receiver.blocking_recv() {
                if exec_traces.2 == true {
                    return Ok::<
                        (
                            massa_execution_exports::SlotAbiCallStack,
                            Vec<massa_execution_exports::types_trace_info::Transfer>,
                            bool,
                        ),
                        tokio::sync::broadcast::error::RecvError,
                    >(exec_traces);
                }
            }
        }
    });
    let broadcast_result_ = join_handle.join().expect("Nothing received from thread");

    // println!("b r: {:?}", broadcast_result_);
    let (broadcast_result, _, _) = broadcast_result_.unwrap();

    let abi_name_1 = "assembly_script_call";
    let traces_1: Vec<(OperationId, Vec<AbiTrace>)> = broadcast_result
        .operation_call_stacks
        .iter()
        .filter_map(|(k, v)| {
            Some((
                k.clone(),
                v.iter()
                    .filter(|t| t.name == abi_name_1)
                    .cloned()
                    .collect::<Vec<AbiTrace>>(),
            ))
        })
        .collect();

    assert_eq!(traces_1.len(), 1); // Only one op
    assert_eq!(traces_1.first().unwrap().1.len(), 1); // Only one transfer_coins
    assert_eq!(
        traces_1.first().unwrap().1.first().unwrap().name,
        abi_name_1
    );

    // filter sub calls
    let abi_name_2 = "assembly_script_transfer_coins";
    let sub_call: Vec<AbiTrace> = traces_1
        .first()
        .unwrap()
        .1
        .first()
        .unwrap()
        .sub_calls
        .as_ref()
        .unwrap()
        .iter()
        .filter(|a| a.name == abi_name_2)
        .cloned()
        .collect();

    println!("params: {:?}", sub_call.first().unwrap().parameters);

    let from_addr = match *CHAINID {
        77 => "AS1aEhosr1ebJJZ7cEMpSVKbY6xp1p4DdXabGb8fdkKKJ6WphGnR".to_string(),
        77658377 => "AS1SnJ12PpHSiNUe9pMqgLVnYu6vZRPha9r97VkoU93mGSXPy36o".to_string(),
        _ => {
            panic!("Invalid chain id for this test");
        }
    };

    assert_eq!(
        sub_call.first().unwrap().parameters,
        vec![
            SCRuntimeAbiTraceValue {
                name: "from_address".to_string(),
                value: SCRuntimeAbiTraceType::String(from_addr)
            },
            SCRuntimeAbiTraceValue {
                name: "to_address".to_string(),
                value: SCRuntimeAbiTraceType::String(
                    "AU12E6N5BFAdC2wyiBV6VJjqkWhpz1kLVp2XpbRdSnL1mKjCWT6oR".to_string()
                )
            },
            SCRuntimeAbiTraceValue {
                name: "raw_amount".to_string(),
                value: SCRuntimeAbiTraceType::U64(1425)
            }
        ]
    );
}

#[cfg(feature = "dump-block")]
#[test]
fn test_dump_block() {
    use crate::storage_backend::StorageBackend;

    // setup the period duration
    let exec_cfg = ExecutionConfig::default();
    let mut foreign_controllers = ExecutionForeignControllers::new_with_mocks();
    let finalized_waitpoint = WaitPoint::new();
    let finalized_waitpoint_trigger_handle = finalized_waitpoint.get_trigger_handle();
    let recipient_address =
        Address::from_public_key(&KeyPair::generate(0).unwrap().get_public_key());
    selector_boilerplate(&mut foreign_controllers.selector_controller);
    final_state_boilerplate(
        &mut foreign_controllers.final_state,
        foreign_controllers.db.clone(),
        &foreign_controllers.selector_controller,
        &mut foreign_controllers.ledger_controller,
        None,
        None,
        None,
        None,
    );
    foreign_controllers
        .final_state
        .write()
        .expect_finalize()
        .times(1)
        .with(
            predicate::eq(Slot::new(1, 0)),
            predicate::always(),
            predicate::always(),
        )
        .returning(move |_, changes, _| {
            // 190 because 100 in the get_balance in the `final_state_boilerplate` and 90 from the transfer.
            assert_eq!(
                changes
                    .ledger_changes
                    .get_balance_or_else(&recipient_address, || None),
                Some(Amount::from_str("190").unwrap())
            );
            // 1.02 for the block rewards
            let total_rewards = exec_cfg
                .block_reward
                .saturating_add(Amount::from_str("10").unwrap()); // add 10 MAS for fees
            let rewards_for_block_creator = total_rewards
                .checked_div_u64(BLOCK_CREDIT_PART_COUNT)
                .expect("critical: total_rewards checked_div factor is 0")
                .saturating_mul_u64(3)
                .saturating_add(
                    total_rewards
                        .checked_rem_u64(BLOCK_CREDIT_PART_COUNT)
                        .expect("critical: total_rewards checked_rem factor is 0"),
                );
            assert_eq!(
                changes.ledger_changes.get_balance_or_else(
                    &Address::from_public_key(
                        &KeyPair::from_str(TEST_SK_1).unwrap().get_public_key()
                    ),
                    || None
                ),
                Some(rewards_for_block_creator)
            );
            finalized_waitpoint_trigger_handle.trigger();
        });
    let mut universe = ExecutionTestUniverse::new(foreign_controllers, exec_cfg.clone());
    // create the operation
    let operation = Operation::new_verifiable(
        Operation {
            fee: Amount::from_str("10").unwrap(),
            expire_period: 10,
            op: OperationType::Transaction {
                recipient_address,
                amount: Amount::from_str("90").unwrap(),
            },
        },
        OperationSerializer::new(),
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        *CHAINID,
    )
    .unwrap();
    // create the block containing the transaction operation
    universe.storage.store_operations(vec![operation.clone()]);
    let block_slot = Slot::new(1, 0);
    let block = ExecutionTestUniverse::create_block(
        &KeyPair::from_str(TEST_SK_1).unwrap(),
        block_slot.clone(),
        vec![operation],
        vec![],
        vec![],
    );
    // store the block in storage
    universe.send_and_finalize(&KeyPair::from_str(TEST_SK_1).unwrap(), block, None);
    finalized_waitpoint.wait();

    std::thread::sleep(Duration::from_secs(1));

    // if the storage backend for the dump-block feature is a rocksdb, this
    // is mandatory (the db must be closed before we can reopen it to check the
    // data)
    drop(universe);

    let block_folder = &exec_cfg.block_dump_folder_path;
    #[cfg(all(feature = "file_storage_backend", not(feature = "db_storage_backend")))]
    let storage_backend =
        crate::storage_backend::FileStorageBackend::new(block_folder.to_owned(), 10);

    #[cfg(feature = "db_storage_backend")]
    let storage_backend =
        crate::storage_backend::RocksDBStorageBackend::new(block_folder.to_owned(), 10);

    let block_content = storage_backend.read(&block_slot).unwrap();
    let filled_block = FilledBlock::decode(&mut Cursor::new(block_content)).unwrap();
    let header_content = filled_block.header.unwrap().content.unwrap();
    let header_slot = header_content.slot.unwrap();
    assert_eq!(header_slot.thread, u32::from(block_slot.thread));
    assert_eq!(header_slot.period, block_slot.period);
    assert_eq!(header_content.endorsements.len(), 0);
    assert_eq!(filled_block.operations.len(), 1);
}

mod query_state_resource_regressions {
    use super::*;
    use crate::controller::{ExecutionControllerImpl, ExecutionInputData};
    use crate::execution::ExecutionState;
    use massa_event_cache::controller::EventCacheController;
    use massa_execution_exports::{ExecutionChannels, ExecutionController};
    use massa_final_state::FinalStateController;
    use massa_metrics::MassaMetrics;
    use massa_models::output_event::{EventExecutionContext, SCOutputEvent};
    use massa_pos_exports::SelectorController;
    use massa_wallet::test_exports::create_test_wallet;
    use parking_lot::{Condvar, Mutex};
    use std::collections::{BTreeSet, VecDeque};
    use std::ops::Bound;

    const ADDRESS_A: &str = "AS12mzL2UWroPV7zzHpwHnnF74op9Gtw7H55fAmXMnCuVZTFSjZCA";
    const ADDRESS_B: &str = "AS12DSPbsNvvdP1ScCivmKpbQfcJJ3tCQFkNb8ewkRuNjsgoL2AeQ";
    const CALLER: &str = "AU1TyzwHarZMQSVJgxku8co7xjrRLnH74nFbNpoqNd98YhJkWgi";
    const BYTECODE: [u8; 2] = [0xca, 0xfe];
    const VALUE: [u8; 2] = [0x10, 0x20];

    /// Construct a synchronous query controller without starting the worker thread.
    /// Callers configure fingerprint and ledger expectations before passing mocks here.
    fn controller(mut foreign: ExecutionForeignControllers) -> ExecutionControllerImpl {
        let config = ExecutionConfig::default();
        selector_boilerplate(&mut foreign.selector_controller);
        final_state_boilerplate(
            &mut foreign.final_state,
            foreign.db.clone(),
            &foreign.selector_controller,
            &mut foreign.ledger_controller,
            None,
            None,
            None,
            None,
        );

        let final_state: Arc<RwLock<dyn FinalStateController>> = foreign.final_state;
        let mip_store = MipStore::try_from((
            get_mip_list(),
            MipStatsConfig {
                block_count_considered: MIP_STORE_STATS_BLOCK_CONSIDERED,
                warn_announced_version_ratio: Ratio::new_raw(30, 100),
            },
        ))
        .expect("mip store creation failed");
        let (slot_tx, _) = tokio::sync::broadcast::channel(1);
        #[cfg(feature = "execution-trace")]
        let (trace_tx, _) = tokio::sync::broadcast::channel(1);
        #[cfg(feature = "execution-info")]
        let (info_tx, _) = tokio::sync::broadcast::channel(1);
        let channels = ExecutionChannels {
            slot_execution_output_sender: slot_tx,
            #[cfg(feature = "execution-trace")]
            slot_execution_traces_sender: trace_tx,
            #[cfg(feature = "execution-info")]
            slot_execution_info_sender: info_tx,
        };
        let wallet = Arc::new(RwLock::new(create_test_wallet(Some(PreHashMap::default()))));
        let metrics = MassaMetrics::new(
            false,
            "0.0.0.0:9898".parse().unwrap(),
            32,
            Duration::from_secs(5),
        )
        .0;
        #[cfg(feature = "dump-block")]
        let block_storage_backend: Arc<RwLock<dyn crate::storage_backend::StorageBackend>> =
            Arc::new(RwLock::new(
                crate::storage_backend::RocksDBStorageBackend::new(
                    config.block_dump_folder_path.clone(),
                    10,
                ),
            ));
        let event_cache: Box<dyn massa_event_cache::controller::EventCacheController> =
            foreign.event_cache_controller;
        let selector: Box<dyn SelectorController> = foreign.selector_controller;
        let state = ExecutionState::new(
            config.clone(),
            final_state,
            mip_store,
            selector,
            channels,
            wallet,
            metrics.clone(),
            event_cache,
            #[cfg(feature = "dump-block")]
            block_storage_backend,
        );
        ExecutionControllerImpl {
            input_data: Arc::new((Condvar::new(), Mutex::new(ExecutionInputData::new(config)))),
            execution_state: Arc::new(RwLock::new(state)),
            massa_metrics: metrics,
        }
    }

    fn event(emitter: Address, slot: Slot, index: u64, data: &str) -> SCOutputEvent {
        SCOutputEvent {
            context: EventExecutionContext {
                slot,
                block: None,
                read_only: false,
                index_in_slot: index,
                call_stack: VecDeque::from([Address::from_str(CALLER).unwrap(), emitter]),
                origin_operation_id: None,
                is_final: true,
                is_error: false,
                deferred_call_id: None,
                async_msg_id: None,
            },
            data: data.to_string(),
        }
    }

    fn fixture() -> (ExecutionControllerImpl, Hash, Vec<SCOutputEvent>) {
        let mut foreign = ExecutionForeignControllers::new_with_mocks();
        let address_a = Address::from_str(ADDRESS_A).unwrap();
        let address_b = Address::from_str(ADDRESS_B).unwrap();
        let keys_a = BTreeSet::from([b"aa".to_vec(), b"bbbb".to_vec()]);
        let keys_b = BTreeSet::new();
        let bytecode = Bytecode(BYTECODE.to_vec());
        foreign
            .ledger_controller
            .set_expectations(|ledger_controller| {
                ledger_controller.expect_get_datastore_keys().returning(
                    move |address, prefix, start_key, end_key, count| {
                        let keys = if *address == address_a {
                            &keys_a
                        } else {
                            &keys_b
                        };
                        Some(
                            keys.range((start_key, end_key))
                                .filter(|key| key.starts_with(prefix))
                                .take(count.map_or(usize::MAX, |count| count as usize))
                                .cloned()
                                .collect(),
                        )
                    },
                );
                ledger_controller
                    .expect_get_data_entry()
                    .returning(move |address, key| {
                        (*address == address_a && key == &b"value"[..]).then(|| VALUE.to_vec())
                    });
                ledger_controller
                    .expect_get_bytecode()
                    .returning(move |_| Some(bytecode.clone()));
            });

        let fingerprint = Hash::compute_from(b"snapshot-a");
        foreign
            .final_state
            .write()
            .expect_get_fingerprint()
            .return_const(fingerprint);

        let events = vec![
            event(address_a, Slot::new(1, 0), 0, "alpha"),
            event(address_b, Slot::new(1, 1), 1, "é"),
        ];
        foreign
            .event_cache_controller
            .save_events(VecDeque::from(events.clone()));
        (controller(foreign), fingerprint, events)
    }

    fn query(
        requests: Vec<ExecutionQueryRequestItem>,
        max_response_size: usize,
        max_event_count: Option<usize>,
        query_state_deadline_ms: Option<u64>,
    ) -> ExecutionQueryRequest {
        ExecutionQueryRequest {
            requests,
            max_response_size,
            max_event_count,
            query_state_deadline_ms,
        }
    }

    fn keys_item(address: Address, is_final: bool) -> ExecutionQueryRequestItem {
        if is_final {
            ExecutionQueryRequestItem::AddressDatastoreKeysFinal {
                address,
                prefix: vec![],
                start_key: Bound::Unbounded,
                end_key: Bound::Unbounded,
                count: None,
            }
        } else {
            ExecutionQueryRequestItem::AddressDatastoreKeysCandidate {
                address,
                prefix: vec![],
                start_key: Bound::Unbounded,
                end_key: Bound::Unbounded,
                count: None,
            }
        }
    }

    fn event_item(emitter: Address) -> ExecutionQueryRequestItem {
        ExecutionQueryRequestItem::Events(EventFilter {
            emitter_address: Some(emitter),
            is_final: Some(true),
            ..Default::default()
        })
    }

    fn assert_keys(
        response: &Result<ExecutionQueryResponseItem, ExecutionQueryError>,
        address: Address,
        is_final: bool,
        expected: BTreeSet<Vec<u8>>,
    ) {
        match response {
            Ok(ExecutionQueryResponseItem::AddressDatastoreKeys(
                keys,
                actual_address,
                actual_final,
            )) => {
                assert_eq!(keys, &expected);
                assert_eq!(*actual_address, address);
                assert_eq!(*actual_final, is_final);
            }
            _ => panic!("unexpected datastore-keys response"),
        }
    }

    fn assert_events(
        response: &Result<ExecutionQueryResponseItem, ExecutionQueryError>,
        expected: &[SCOutputEvent],
    ) {
        match response {
            Ok(ExecutionQueryResponseItem::Events(events)) => assert_eq!(events, expected),
            _ => panic!("unexpected events response"),
        }
    }

    fn assert_too_large(
        response: &Result<ExecutionQueryResponseItem, ExecutionQueryError>,
        expected: &str,
    ) {
        match response {
            Err(ExecutionQueryError::TooLargeResponse(message)) => assert_eq!(message, expected),
            _ => panic!("expected TooLargeResponse: {expected}"),
        }
    }

    #[test]
    fn datastore_keys_final_candidate_and_empty_budget() {
        let (controller, _, _) = fixture();
        let address_a = Address::from_str(ADDRESS_A).unwrap();
        let address_b = Address::from_str(ADDRESS_B).unwrap();
        let keys = BTreeSet::from([b"aa".to_vec(), b"bbbb".to_vec()]);
        let response = controller.query_state(query(
            vec![keys_item(address_a, true), keys_item(address_a, false)],
            12,
            None,
            None,
        ));
        assert_keys(&response.responses[0], address_a, true, keys.clone());
        assert_keys(&response.responses[1], address_a, false, keys);

        let response = controller.query_state(query(
            vec![keys_item(address_b, true), keys_item(address_b, false)],
            0,
            None,
            None,
        ));
        assert_keys(&response.responses[0], address_b, true, BTreeSet::new());
        assert_keys(&response.responses[1], address_b, false, BTreeSet::new());

        let response = controller.query_state(query(
            vec![
                keys_item(address_a, true),
                ExecutionQueryRequestItem::AddressExistsFinal(address_a),
            ],
            0,
            None,
            None,
        ));
        assert_too_large(
            &response.responses[0],
            "query response size would exceed limit of 0 bytes (current 0, item 6)",
        );
        assert!(matches!(
            &response.responses[1],
            Ok(ExecutionQueryResponseItem::Boolean(true))
        ));
    }

    #[test]
    fn keys_bytecode_value_and_boolean_share_exact_byte_budget() {
        let (controller, _, _) = fixture();
        let address_a = Address::from_str(ADDRESS_A).unwrap();
        let response = controller.query_state(query(
            vec![
                keys_item(address_a, false),
                ExecutionQueryRequestItem::AddressExistsFinal(address_a),
                ExecutionQueryRequestItem::AddressBytecodeFinal(address_a),
                ExecutionQueryRequestItem::AddressDatastoreValueCandidate {
                    addr: address_a,
                    key: b"value".to_vec(),
                },
            ],
            10,
            None,
            None,
        ));
        assert_eq!(response.responses.len(), 4);
        assert_keys(
            &response.responses[0],
            address_a,
            false,
            BTreeSet::from([b"aa".to_vec(), b"bbbb".to_vec()]),
        );
        assert!(matches!(
            &response.responses[1],
            Ok(ExecutionQueryResponseItem::Boolean(true))
        ));
        assert!(matches!(
            &response.responses[2],
            Ok(ExecutionQueryResponseItem::Bytecode(Bytecode(bytes)))
                if bytes.as_slice() == BYTECODE.as_slice()
        ));
        assert!(matches!(
            &response.responses[3],
            Ok(ExecutionQueryResponseItem::DatastoreValue(value))
                if value.as_slice() == VALUE.as_slice()
        ));

        let response = controller.query_state(query(
            vec![
                keys_item(address_a, true),
                ExecutionQueryRequestItem::AddressBytecodeFinal(address_a),
                ExecutionQueryRequestItem::AddressDatastoreValueFinal {
                    addr: address_a,
                    key: b"value".to_vec(),
                },
            ],
            9,
            None,
            None,
        ));
        assert_keys(
            &response.responses[0],
            address_a,
            true,
            BTreeSet::from([b"aa".to_vec(), b"bbbb".to_vec()]),
        );
        assert!(matches!(
            &response.responses[1],
            Ok(ExecutionQueryResponseItem::Bytecode(_))
        ));
        assert_too_large(
            &response.responses[2],
            "query response size would exceed limit of 9 bytes (current 8, item 2)",
        );
    }

    #[test]
    fn rejected_keys_do_not_spend_bytes_before_value() {
        let (controller, _, _) = fixture();
        let address_a = Address::from_str(ADDRESS_A).unwrap();
        let response = controller.query_state(query(
            vec![
                keys_item(address_a, false),
                ExecutionQueryRequestItem::AddressDatastoreValueFinal {
                    addr: address_a,
                    key: b"value".to_vec(),
                },
            ],
            5,
            None,
            None,
        ));
        assert_too_large(
            &response.responses[0],
            "query response size would exceed limit of 5 bytes (current 0, item 6)",
        );
        assert!(matches!(
            &response.responses[1],
            Ok(ExecutionQueryResponseItem::DatastoreValue(value))
                if value.as_slice() == VALUE.as_slice()
        ));
    }

    #[test]
    fn events_use_utf8_data_and_full_context_at_exact_boundaries() {
        let (controller, _, events) = fixture();
        assert_eq!(events[0].data.len(), 5);
        assert_eq!(events[1].data.len(), 2, "é is two UTF-8 bytes");
        // Logical budget: UTF-8 data plus the current 128-byte estimate per context.
        for (emitter, expected, bytes) in [
            (
                Some(Address::from_str(ADDRESS_A).unwrap()),
                &events[..1],
                133,
            ),
            (
                Some(Address::from_str(ADDRESS_B).unwrap()),
                &events[1..],
                130,
            ),
            (None, &events[..], 263),
        ] {
            let filter = EventFilter {
                emitter_address: emitter,
                is_final: Some(true),
                ..Default::default()
            };
            let response = controller.query_state(query(
                vec![ExecutionQueryRequestItem::Events(filter.clone())],
                bytes,
                None,
                None,
            ));
            assert_events(&response.responses[0], expected);
            let response = controller.query_state(query(
                vec![ExecutionQueryRequestItem::Events(filter)],
                bytes - 1,
                None,
                None,
            ));
            assert_too_large(
                &response.responses[0],
                &format!(
                    "query response size would exceed limit of {} bytes (current 0, item {})",
                    bytes - 1,
                    bytes
                ),
            );
        }
    }

    #[test]
    fn event_and_key_payloads_share_the_byte_budget() {
        let (controller, _, events) = fixture();
        let address_a = Address::from_str(ADDRESS_A).unwrap();
        let response = controller.query_state(query(
            vec![event_item(address_a), keys_item(address_a, true)],
            139,
            None,
            None,
        ));
        assert_events(&response.responses[0], &events[..1]);
        assert_keys(
            &response.responses[1],
            address_a,
            true,
            BTreeSet::from([b"aa".to_vec(), b"bbbb".to_vec()]),
        );

        let response = controller.query_state(query(
            vec![event_item(address_a), keys_item(address_a, false)],
            138,
            None,
            None,
        ));
        assert_events(&response.responses[0], &events[..1]);
        assert_too_large(
            &response.responses[1],
            "query response size would exceed limit of 138 bytes (current 133, item 6)",
        );
    }

    #[test]
    fn event_quota_is_shared_spent_on_oversize_and_reset_per_batch() {
        let (controller, _, events) = fixture();
        let address_a = Address::from_str(ADDRESS_A).unwrap();
        let address_b = Address::from_str(ADDRESS_B).unwrap();
        let response = controller.query_state(query(
            vec![
                event_item(address_a),
                event_item(address_b),
                ExecutionQueryRequestItem::AddressExistsFinal(address_a),
            ],
            263,
            Some(1),
            None,
        ));
        assert_events(&response.responses[0], &events[..1]);
        assert_too_large(
            &response.responses[1],
            "event budget for this batch is exhausted",
        );
        assert!(matches!(
            &response.responses[2],
            Ok(ExecutionQueryResponseItem::Boolean(true))
        ));

        let response = controller.query_state(query(
            vec![event_item(address_a), event_item(address_b)],
            263,
            None,
            None,
        ));
        assert_events(&response.responses[0], &events[..1]);
        assert_events(&response.responses[1], &events[1..]);

        let response =
            controller.query_state(query(vec![event_item(address_a)], 263, Some(0), None));
        assert_too_large(
            &response.responses[0],
            "event budget for this batch is exhausted",
        );

        let response =
            controller.query_state(query(vec![event_item(address_b)], 263, Some(1), None));
        assert_events(&response.responses[0], &events[1..]);

        let response = controller.query_state(query(
            vec![event_item(address_a), event_item(address_b)],
            132,
            Some(1),
            None,
        ));
        assert_too_large(
            &response.responses[0],
            "query response size would exceed limit of 132 bytes (current 0, item 133)",
        );
        assert_too_large(
            &response.responses[1],
            "event budget for this batch is exhausted",
        );
    }

    #[test]
    fn deadline_zero_preserves_first_item_and_batch_metadata() {
        let (controller, fingerprint, events) = fixture();
        let address_a = Address::from_str(ADDRESS_A).unwrap();
        let requests = || {
            vec![
                event_item(address_a),
                keys_item(address_a, true),
                ExecutionQueryRequestItem::AddressExistsFinal(address_a),
            ]
        };
        let response = controller.query_state(query(requests(), 139, None, Some(0)));
        assert_eq!(response.responses.len(), 3);
        assert_events(&response.responses[0], &events[..1]);
        for remaining in &response.responses[1..] {
            assert!(matches!(
                remaining,
                Err(ExecutionQueryError::TooLargeResponse(message))
                    if message == "query_state deadline exceeded"
            ));
        }
        assert_eq!(response.candidate_cursor, Slot::new(0, 0));
        assert_eq!(response.final_cursor, Slot::new(0, 0));
        assert_eq!(response.final_state_fingerprint, fingerprint);

        let response = controller.query_state(query(requests(), 139, None, None));
        assert_events(&response.responses[0], &events[..1]);
        assert_keys(
            &response.responses[1],
            address_a,
            true,
            BTreeSet::from([b"aa".to_vec(), b"bbbb".to_vec()]),
        );
        assert!(matches!(
            &response.responses[2],
            Ok(ExecutionQueryResponseItem::Boolean(true))
        ));
        assert_eq!(response.candidate_cursor, Slot::new(0, 0));
        assert_eq!(response.final_cursor, Slot::new(0, 0));
        assert_eq!(response.final_state_fingerprint, fingerprint);
    }

    #[test]
    fn batch_atomicity_preserved_lock_held_for_the_whole_batch() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        use std::thread;
        use std::time::Instant;

        // Watchdogs detect a stalled test; elapsed time is never the consistency oracle.
        const WATCHDOG: Duration = Duration::from_secs(30);
        let epoch_b = Arc::new(AtomicBool::new(false));
        let mut foreign = ExecutionForeignControllers::new_with_mocks();
        let fingerprint_epoch = epoch_b.clone();
        foreign
            .final_state
            .write()
            .expect_get_fingerprint()
            .returning(move || {
                Hash::compute_from(if fingerprint_epoch.load(Ordering::SeqCst) {
                    b"snapshot-b"
                } else {
                    b"snapshot-a"
                })
            });
        let (entered_tx, entered_rx) = mpsc::channel();
        let (resume_tx, resume_rx) = mpsc::channel();
        let resume_rx = Mutex::new(resume_rx);
        let first = AtomicBool::new(true);
        let ledger_epoch = epoch_b.clone();
        foreign.ledger_controller.set_expectations(|ledger| {
            ledger.expect_get_bytecode().returning(move |_| {
                let byte = if ledger_epoch.load(Ordering::SeqCst) {
                    2
                } else {
                    1
                };
                if first.swap(false, Ordering::SeqCst) {
                    entered_tx.send(()).unwrap();
                    resume_rx
                        .lock()
                        .recv_timeout(WATCHDOG)
                        .expect("first getter was not resumed");
                }
                Some(Bytecode(vec![byte]))
            });
        });
        let controller = Arc::new(controller(foreign));
        let address = Address::from_str(ADDRESS_A).unwrap();
        let requests = move || {
            query(
                vec![
                    ExecutionQueryRequestItem::AddressBytecodeFinal(address),
                    ExecutionQueryRequestItem::AddressBytecodeFinal(address),
                ],
                2,
                None,
                None,
            )
        };
        let (result_tx, result_rx) = mpsc::channel();
        let reader_controller = controller.clone();
        let reader = thread::spawn(move || {
            result_tx
                .send(reader_controller.query_state(requests()))
                .unwrap();
        });
        entered_rx
            .recv_timeout(WATCHDOG)
            .expect("query never entered its first getter");

        let writer_state = controller.execution_state.clone();
        let (written_tx, written_rx) = mpsc::channel();
        let writer = thread::spawn(move || {
            let mut state = writer_state.write();
            state.active_cursor = Slot::new(2, 1);
            state.final_cursor = Slot::new(2, 0);
            // All mock data/fingerprint changes obey the same real state write lock.
            epoch_b.store(true, Ordering::SeqCst);
            drop(state);
            written_tx.send(()).unwrap();
        });
        let watchdog = Instant::now() + WATCHDOG;
        // The getter retains a reader. parking_lot blocks new readers once a writer
        // is pending, so None proves the writer is queued before the getter resumes.
        while controller.execution_state.try_read().is_some() {
            assert!(Instant::now() < watchdog, "writer never became pending");
            thread::yield_now();
        }
        resume_tx.send(()).unwrap();
        let before = result_rx
            .recv_timeout(WATCHDOG)
            .expect("query did not finish");
        written_rx
            .recv_timeout(WATCHDOG)
            .expect("writer did not finish");
        reader.join().unwrap();
        writer.join().unwrap();
        let after = controller.query_state(requests());
        for (response, byte, candidate, final_cursor, fingerprint) in [
            (
                before,
                1,
                Slot::new(0, 0),
                Slot::new(0, 0),
                Hash::compute_from(b"snapshot-a"),
            ),
            (
                after,
                2,
                Slot::new(2, 1),
                Slot::new(2, 0),
                Hash::compute_from(b"snapshot-b"),
            ),
        ] {
            assert_eq!(response.responses.len(), 2);
            for item in response.responses {
                match item {
                    Ok(ExecutionQueryResponseItem::Bytecode(Bytecode(bytes))) => {
                        assert_eq!(bytes, vec![byte])
                    }
                    _ => panic!("expected a complete bytecode response"),
                }
            }
            assert_eq!(response.candidate_cursor, candidate);
            assert_eq!(response.final_cursor, final_cursor);
            assert_eq!(response.final_state_fingerprint, fingerprint);
        }
    }
}
