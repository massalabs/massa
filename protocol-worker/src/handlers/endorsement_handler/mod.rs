use std::thread::JoinHandle;

use core_channel::{receiver::CoreReceiver, sender::CoreSender};
use core_metrics::CoreMetrics;
use core_models::{endorsement::SecureShareEndorsement, timeslots::get_block_slot_timestamp};
use core_pool_exports::PoolController;
use core_pos_exports::SelectorController;
use core_protocol_exports::ProtocolConfig;
use core_storage::Storage;
use core_time::CoreTime;

use crate::wrap_network::ActiveConnectionsTrait;

use self::{
    cache::SharedEndorsementCache, commands_propagation::EndorsementHandlerPropagationCommand,
    commands_retrieval::EndorsementHandlerRetrievalCommand, propagation::start_propagation_thread,
    retrieval::start_retrieval_thread,
};

pub mod cache;
pub mod commands_propagation;
pub mod commands_retrieval;
mod messages;
mod propagation;
mod retrieval;

pub(crate) use messages::{EndorsementMessage, EndorsementMessageSerializer};
pub(crate) use retrieval::note_endorsements_from_peer;

use super::peer_handler::models::{PeerManagementCmd, PeerMessageTuple};

/// Returns true if the inclusion slot of the endorsement is recent enough for the
/// endorsement to still be worth processing and relaying
/// (see `max_endorsements_propagation_time`).
///
/// This is the single freshness policy for endorsements: it is applied both when receiving
/// them from a peer and right before propagating them, so that callers reaching propagation
/// directly (the factory, the gRPC `send_endorsements` endpoint) cannot make us rebroadcast
/// obsolete endorsements.
pub(crate) fn is_endorsement_fresh(
    endorsement: &SecureShareEndorsement,
    config: &ProtocolConfig,
    now: CoreTime,
) -> bool {
    match get_block_slot_timestamp(
        config.thread_count,
        config.t0,
        config.genesis_timestamp,
        endorsement.content.slot,
    ) {
        Ok(t) => t.saturating_add(config.max_endorsements_propagation_time) >= now,
        Err(_) => false,
    }
}

pub struct EndorsementHandler {
    pub endorsement_retrieval_thread: Option<(
        CoreSender<EndorsementHandlerRetrievalCommand>,
        JoinHandle<()>,
    )>,
    pub endorsement_propagation_thread: Option<(
        CoreSender<EndorsementHandlerPropagationCommand>,
        JoinHandle<()>,
    )>,
}

impl EndorsementHandler {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pool_controller: Box<dyn PoolController>,
        selector_controller: Box<dyn SelectorController>,
        cache: SharedEndorsementCache,
        storage: Storage,
        config: ProtocolConfig,
        active_connections: Box<dyn ActiveConnectionsTrait>,
        receiver: CoreReceiver<PeerMessageTuple>,
        sender_retrieval_ext: CoreSender<EndorsementHandlerRetrievalCommand>,
        receiver_retrieval_ext: CoreReceiver<EndorsementHandlerRetrievalCommand>,
        local_sender: CoreSender<EndorsementHandlerPropagationCommand>,
        local_receiver: CoreReceiver<EndorsementHandlerPropagationCommand>,
        sender_peer_cmd: CoreSender<PeerManagementCmd>,
        core_metrics: CoreMetrics,
    ) -> Self {
        let endorsement_retrieval_thread = start_retrieval_thread(
            receiver,
            receiver_retrieval_ext,
            local_sender.clone(),
            sender_peer_cmd,
            cache.clone(),
            selector_controller,
            pool_controller,
            config.clone(),
            storage.clone_without_refs(),
            core_metrics,
        );

        let endorsement_propagation_thread =
            start_propagation_thread(local_receiver, cache, config, active_connections);
        Self {
            endorsement_retrieval_thread: Some((
                sender_retrieval_ext,
                endorsement_retrieval_thread,
            )),
            endorsement_propagation_thread: Some((local_sender, endorsement_propagation_thread)),
        }
    }

    pub fn stop(&mut self) {
        if let Some((tx, thread)) = self.endorsement_retrieval_thread.take() {
            let _ = tx.send(EndorsementHandlerRetrievalCommand::Stop);
            thread.join().unwrap();
        }
        if let Some((tx, thread)) = self.endorsement_propagation_thread.take() {
            let _ = tx.send(EndorsementHandlerPropagationCommand::Stop);
            thread.join().unwrap();
        }
    }
}
