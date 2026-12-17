#![allow(unused_imports)]
use std::thread::JoinHandle;

use core_channel::{sender::CoreSender, CoreChannel};
use core_db_exports::ShareableCoreDBController;
use core_execution_exports::ExecutionController;
use core_metrics::CoreMetrics;
use core_models::{address::Address, slot::Slot, timeslots::get_latest_block_slot_at_timestamp};
use core_pool_exports::PoolController;
use core_time::CoreTime;
use core_versioning::versioning::MipStore;
use crossbeam_channel::{select, tick};
use tracing::info;
use tracing::warn;

pub struct CoreSurvey {}

pub struct CoreSurveyStopper {
    tx_stopper: Option<CoreSender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl CoreSurveyStopper {
    pub fn stop(&mut self) {
        if let Some(tx) = self.tx_stopper.take() {
            info!("CoreSurvey | Stopping");
            if let Err(e) = tx.send(()) {
                warn!("failed to send stop signal to massa survey thread: {:?}", e);
            }
        }
        if let Some(handle) = self.handle.take() {
            match handle.join() {
                Ok(_) => info!("CoreSurvey | Stopped"),
                Err(_) => warn!("failed to join massa survey thread"),
            }
        }
    }
}

impl CoreSurvey {
    #[allow(unused_variables)]
    // config : (thread_count, t0, genesis_timestamp, periods_per_cycle, last_start_period)
    pub fn run(
        tick_delay: std::time::Duration,
        execution_controller: Box<dyn ExecutionController>,
        pool_controller: Box<dyn PoolController>,
        db: ShareableCoreDBController,
        core_metrics: CoreMetrics,
        config: (u8, CoreTime, CoreTime, u64, u64),
        mip_store: MipStore,
    ) -> CoreSurveyStopper {
        if core_metrics.is_enabled() {
            #[cfg(all(not(feature = "sandbox"), not(test)))]
            {
                // massa-survey
                const THREAD_NAME: &str = "massa-survey";

                let mut data_sent = 0;
                let mut data_received = 0;
                let (tx_stop, rx_stop) = CoreChannel::new("core_survey_stop".to_string(), Some(1));
                let update_tick = tick(tick_delay);
                match std::thread::Builder::new()
                    .name(THREAD_NAME.to_string())
                    .spawn(move || loop {
                        select! {
                            recv(rx_stop) -> _ => {
                                break;
                            },
                            recv(update_tick) -> _ => {
                                let (
                                    active_in_connections,
                                    active_out_connections,
                                    new_data_sent,
                                    new_data_received,
                                ) = core_metrics.get_metrics_for_survey_thread();

                                if active_in_connections + active_out_connections == 0 {
                                    warn!("PEERNET | No active connections");
                                }

                                if new_data_sent == data_sent && new_data_received == data_received {
                                    let now = CoreTime::now();
                                    if now > config.2 {
                                        warn!("PEERNET | No data sent or received since 5s");
                                    }
                                } else {
                                    data_sent = new_data_sent;
                                    data_received = new_data_received;
                                }

                                {
                                           // update stakers / rolls
                                    let now = CoreTime::now();

                                    let curr_cycle =
                                        match get_latest_block_slot_at_timestamp(config.0, config.1, config.2, now)
                                        {
                                            Ok(Some(cur_slot)) if cur_slot.period <= config.4 => {
                                                Slot::new(config.4, 0).get_cycle(config.3)
                                            }
                                            Ok(Some(cur_slot)) => cur_slot.get_cycle(config.3),
                                            Ok(None) => 0,
                                            Err(e) => {
                                                warn!(
                                                "CoreSurvey | Failed to get latest block slot at timestamp: {:?}",
                                                e
                                            );
                                                continue;
                                            }
                                        };

                                    let staker_vec = execution_controller
                                        .get_cycle_active_rolls(curr_cycle)
                                        .into_iter()
                                        .collect::<Vec<(Address, u64)>>();

                                    core_metrics.set_stakers(staker_vec.len());
                                    let rolls_count = staker_vec.iter().map(|(_, r)| *r).sum::<u64>();
                                    core_metrics.set_rolls(rolls_count as usize);
                                    let current_slot = get_latest_block_slot_at_timestamp(config.0, config.1, config.2, now).unwrap_or(None).unwrap_or(Slot::new(0, 0));
                                    core_metrics.set_current_time_thread(current_slot.thread);
                                    core_metrics.set_current_time_period(current_slot.period);
                                }

                                {
                                    core_metrics.set_operations_pool(pool_controller.get_operation_count(None).unwrap_or(0));
                                    core_metrics.set_endorsements_pool(pool_controller.get_endorsement_count(None).unwrap_or(0));
                                    core_metrics.set_denunciations_pool(pool_controller.get_denunciation_count(None).unwrap_or(0));

                                    let count = std::thread::available_parallelism()
                                    .unwrap_or(std::num::NonZeroUsize::MIN)
                                    .get();
                                    core_metrics.set_available_processors(count);
                                }

                                {
                                    core_metrics.set_network_current_version(mip_store.get_network_version_current());
                                    let network_stats= mip_store.0.read().get_network_versions_stats();
                                    core_metrics.update_network_version_vote(network_stats);
                                }

                                {
                                    let change_history_sizes = db.read().get_change_history_sizes();
                                    core_metrics.set_db_change_history_size(change_history_sizes.0);
                                    core_metrics.set_db_change_versioning_history_size(change_history_sizes.1);
                                }

                                {
                                    let module_lru_cache_memory_usage = execution_controller.get_module_lru_cache_memory_usage();
                                    core_metrics.set_module_lru_cache_memory_usage(module_lru_cache_memory_usage);
                                }

                                {
                                    let active_history_total_event_len = execution_controller.get_active_history_total_event_len();
                                    core_metrics.set_active_history_total_event_len(active_history_total_event_len);
                                }
                            }
                        }
                    }) {
                    Ok(handle) => CoreSurveyStopper { handle: Some(handle), tx_stopper: Some(tx_stop) },
                    Err(e) => {
                        warn!("CoreSurvey | Failed to spawn survey thread: {:?}", e);
                        CoreSurveyStopper { handle: None, tx_stopper: None}
                    }
                }
            }

            #[cfg(any(feature = "sandbox", test))]
            {
                CoreSurveyStopper {
                    handle: None,
                    tx_stopper: None,
                }
            }
        } else {
            CoreSurveyStopper {
                handle: None,
                tx_stopper: None,
            }
        }
    }
}
