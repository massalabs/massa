use core_consensus_exports::ConsensusController;
use core_models::block::Block;
use core_pool_exports::PoolController;
use core_pos_exports::SelectorController;
use core_protocol_exports::ProtocolController;
use core_storage::Storage;

/// History of block production from latest to oldest
/// todo: redesign type (maybe add slots, draws...)
pub type ProductionHistory = Vec<Block>;

/// List of channels the factory will send commands to
#[derive(Clone)]
pub struct FactoryChannels {
    /// selector controller to get draws
    pub selector: Box<dyn SelectorController>,
    /// consensus controller
    pub consensus: Box<dyn ConsensusController>,
    /// pool controller
    pub pool: Box<dyn PoolController>,
    /// protocol controller
    pub protocol: Box<dyn ProtocolController>,
    /// storage instance
    pub storage: Storage,
}
