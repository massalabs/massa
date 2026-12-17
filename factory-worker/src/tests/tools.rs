use core_channel::sender::CoreSender;
use core_channel::CoreChannel;
use core_consensus_exports::MockConsensusController;
use core_models::config::MIP_STORE_STATS_BLOCK_CONSIDERED;
use core_versioning::mips::get_mip_list;
use core_versioning::versioning::MipStatsConfig;
use core_versioning::versioning::MipStore;
use num::rational::Ratio;
use parking_lot::RwLock;
use std::sync::Arc;
use std::thread::JoinHandle;

use core_factory_exports::{test_exports::create_empty_block, FactoryChannels, FactoryConfig};
use core_models::{address::Address, block_id::BlockId, prehash::PreHashMap, slot::Slot};
use core_pool_exports::MockPoolController;
use core_pos_exports::MockSelectorController;
use core_protocol_exports::MockProtocolController;
use core_signature::KeyPair;
use core_storage::Storage;
use core_time::CoreTime;

use crate::block_factory::BlockFactoryWorker;
use crate::endorsement_factory::EndorsementFactoryWorker;
use core_wallet::test_exports::create_test_wallet;

/// This structure store all information and links to creates tests for the factory.
pub struct BlockTestFactory {
    _factory_config: FactoryConfig,
    thread: Option<(CoreSender<()>, JoinHandle<()>)>,
    _genesis_blocks: Vec<(BlockId, u64)>,
    pub(crate) _storage: Storage,
    _keypair: KeyPair,
}

impl BlockTestFactory {
    /// Initialize a new factory and all mocks with default data
    /// Arguments:
    /// - `keypair`: this keypair will be the one added to the wallet that will be used to produce all blocks
    ///
    /// Returns
    /// - `TestFactory`: the structure that will be used to manage the tests
    pub fn new(
        default_keypair: &KeyPair,
        mut storage: Storage,
        consensus_controller: Box<MockConsensusController>,
        selector_controller: Box<MockSelectorController>,
        pool_controller: Box<MockPoolController>,
    ) -> BlockTestFactory {
        let mut protocol_controller = Box::new(MockProtocolController::new());
        let block_protocol_controller = Box::new(MockProtocolController::new());
        protocol_controller
            .expect_clone_box()
            .return_once(move || block_protocol_controller);
        let mut factory_config = FactoryConfig::default();
        factory_config.genesis_timestamp = factory_config
            .genesis_timestamp
            .checked_sub(factory_config.t0.checked_div_u64(2).unwrap())
            .unwrap();
        let producer_keypair = default_keypair;
        let producer_address = Address::from_public_key(&producer_keypair.get_public_key());
        let mut accounts = PreHashMap::default();

        let mut genesis_blocks = vec![];
        for i in 0..factory_config.thread_count {
            let block = create_empty_block(producer_keypair, &Slot::new(0, i));
            genesis_blocks.push((block.id, 0));
            storage.store_block(block);
        }

        accounts.insert(producer_address, producer_keypair.clone());

        let mip_stats_config = MipStatsConfig {
            block_count_considered: MIP_STORE_STATS_BLOCK_CONSIDERED,
            warn_announced_version_ratio: Ratio::new_raw(30, 100),
        };
        let mip_store = MipStore::try_from((get_mip_list(), mip_stats_config))
            .expect("Cannot create MIP store");

        let wallet = create_test_wallet(Some(accounts));
        let (tx, rx) = CoreChannel::new(String::from("test_block_factory"), None);
        let join_handle = BlockFactoryWorker::spawn(
            factory_config.clone(),
            Arc::new(RwLock::new(wallet)),
            FactoryChannels {
                selector: selector_controller,
                consensus: consensus_controller,
                pool: pool_controller,
                protocol: protocol_controller,
                storage: storage.clone_without_refs(),
            },
            rx,
            mip_store,
        );

        BlockTestFactory {
            _factory_config: factory_config,
            thread: Some((tx, join_handle)),
            _genesis_blocks: genesis_blocks,
            _storage: storage,
            _keypair: default_keypair.clone(),
        }
    }

    pub fn stop(&mut self) {
        if let Some((tx, join_handle)) = self.thread.take() {
            tx.send(()).unwrap();
            join_handle.join().unwrap();
        }
    }
}

pub struct EndorsementTestFactory {
    _factory_config: FactoryConfig,
    thread: Option<(CoreSender<()>, JoinHandle<()>)>,
    _genesis_blocks: Vec<(BlockId, u64)>,
    pub(crate) _storage: Storage,
    _keypair: KeyPair,
}

impl EndorsementTestFactory {
    /// Initialize a new factory and all mocks with default data
    /// Arguments:
    /// - `keypair`: this keypair will be the one added to the wallet that will be used to produce all blocks
    ///
    /// Returns
    /// - `TestFactory`: the structure that will be used to manage the tests
    pub fn new(
        default_keypair: &KeyPair,
        mut storage: Storage,
        consensus_controller: Box<MockConsensusController>,
        selector_controller: Box<MockSelectorController>,
        pool_controller: Box<MockPoolController>,
        protocol_controller: Box<MockProtocolController>,
    ) -> EndorsementTestFactory {
        let mut factory_config = FactoryConfig::default();
        let producer_keypair = default_keypair;
        let producer_address = Address::from_public_key(&producer_keypair.get_public_key());
        let mut accounts = PreHashMap::default();

        let mut genesis_blocks = vec![];
        for i in 0..factory_config.thread_count {
            let block = create_empty_block(producer_keypair, &Slot::new(0, i));
            genesis_blocks.push((block.id, 0));
            storage.store_block(block);
        }

        accounts.insert(producer_address, producer_keypair.clone());

        let wallet = create_test_wallet(Some(accounts));
        // the endorsements of slot (1, 0) are made one slot duration after the factory starts
        // (wallet creation is slow, so this is set right before the start):
        // the factory never endorses a slot whose endorsement instant is already past when it starts
        factory_config.genesis_timestamp = CoreTime::now()
            .checked_sub(factory_config.t0.checked_div_u64(2).unwrap())
            .unwrap()
            .checked_add(
                factory_config
                    .t0
                    .checked_div_u64(factory_config.thread_count as u64)
                    .unwrap(),
            )
            .unwrap();
        let (tx, rx) = CoreChannel::new(String::from("test_block_factory"), None);
        let join_handle = EndorsementFactoryWorker::spawn(
            factory_config.clone(),
            Arc::new(RwLock::new(wallet)),
            FactoryChannels {
                selector: selector_controller,
                consensus: consensus_controller,
                pool: pool_controller,
                protocol: protocol_controller,
                storage: storage.clone_without_refs(),
            },
            rx,
        );

        EndorsementTestFactory {
            _factory_config: factory_config,
            thread: Some((tx, join_handle)),
            _genesis_blocks: genesis_blocks,
            _storage: storage,
            _keypair: default_keypair.clone(),
        }
    }

    pub fn stop(&mut self) {
        if let Some((tx, join_handle)) = self.thread.take() {
            tx.send(()).unwrap();
            join_handle.join().unwrap();
        }
    }
}
