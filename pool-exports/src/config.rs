//! Copyright (c) 2022 MASSA LABS <info@massa.net>

use core_models::amount::Amount;
use core_time::CoreTime;
use serde::{Deserialize, Serialize};

/// Pool configuration
#[derive(Debug, Deserialize, Serialize, Clone, Copy)]
pub struct PoolConfig {
    /// thread count
    pub thread_count: u8,
    /// maximal total block operations size
    pub max_block_size: u32,
    /// maximal gas per block
    pub max_block_gas: u64,
    /// Gas used by any operation
    pub base_operation_gas_cost: u64,
    /// Amount required for a SinglePass compilation (ExecuteSC operation)
    pub sp_compilation_cost: u64,
    /// cost (in coins) of a single roll
    pub roll_price: Amount,
    /// operation validity periods
    pub operation_validity_periods: u64,
    /// operation pool refresh interval
    pub operation_pool_refresh_interval: CoreTime,
    /// operation pool buffer swap interval
    pub operation_pool_swap_interval: CoreTime,
    /// endorsement pool buffer swap interval
    pub endorsement_pool_swap_interval: CoreTime,
    /// denunciation pool refresh interval
    pub denunciation_pool_refresh_interval: CoreTime,
    /// denunciation pool buffer swap interval
    pub denunciation_pool_swap_interval: CoreTime,
    /// max delay in the future for operation validity start
    pub operation_max_future_start_delay: CoreTime,
    /// max operations per block
    pub max_operations_per_block: u32,
    /// max operation pool size per thread (in number of operations)
    pub max_operation_pool_size: usize,
    /// max excess on pool size (in-between refreshes)
    pub max_operation_pool_excess_items: usize,
    /// max endorsement pool size per thread (in number of endorsements)
    pub max_endorsements_pool_size_per_thread: usize,
    /// max number of endorsements per block
    pub max_block_endorsement_count: u32,
    /// operations channel capacity
    pub operations_channel_size: usize,
    /// endorsements channel capacity
    pub endorsements_channel_size: usize,
    /// denunciations channel capacity
    pub denunciations_channel_size: usize,
    /// whether operations broadcast is enabled
    pub broadcast_enabled: bool,
    /// broadcast endorsements channel capacity
    pub broadcast_endorsements_channel_capacity: usize,
    /// broadcast operations channel capacity
    pub broadcast_operations_channel_capacity: usize,
    /// genesis timestamp
    pub genesis_timestamp: CoreTime,
    /// period duration
    pub t0: CoreTime,
    /// cycle duration in periods
    pub periods_per_cycle: u64,
    /// denunciation expiration (in periods)
    pub denunciation_expire_periods: u64,
    /// max number of denunciations that can be included in a block header
    pub max_denunciations_per_block_header: u32,
    /// Minimum acceptable fees to include an operation in a block
    pub minimal_fees: Amount,
    /// last_start_period
    /// * If start all new network: set to 0
    /// * If from snapshot: retrieve from args
    /// * If from bootstrap: set during bootstrap
    pub last_start_period: u64,
}
