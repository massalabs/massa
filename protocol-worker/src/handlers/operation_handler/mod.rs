use std::thread::JoinHandle;

use core_channel::{receiver::CoreReceiver, sender::CoreSender};
use core_metrics::CoreMetrics;
use core_pool_exports::PoolController;
use core_protocol_exports::ProtocolConfig;
use core_storage::Storage;

use crate::wrap_network::ActiveConnectionsTrait;

use self::{
    cache::SharedOperationCache, commands_propagation::OperationHandlerPropagationCommand,
    commands_retrieval::OperationHandlerRetrievalCommand, propagation::start_propagation_thread,
    retrieval::start_retrieval_thread,
};

pub mod cache;
pub mod commands_propagation;
pub mod commands_retrieval;
mod messages;
mod propagation;
mod retrieval;

pub(crate) use messages::{OperationMessage, OperationMessageSerializer};
pub(crate) use retrieval::{is_block_intrinsic_operation_failure, note_operations_from_peer};

use super::peer_handler::models::{PeerManagementCmd, PeerMessageTuple};

pub struct OperationHandler {
    pub operation_retrieval_thread:
        Option<(CoreSender<OperationHandlerRetrievalCommand>, JoinHandle<()>)>,
    pub operation_propagation_thread: Option<(
        CoreSender<OperationHandlerPropagationCommand>,
        JoinHandle<()>,
    )>,
}

impl OperationHandler {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pool_controller: Box<dyn PoolController>,
        storage: Storage,
        config: ProtocolConfig,
        cache: SharedOperationCache,
        active_connections: Box<dyn ActiveConnectionsTrait>,
        receiver_network: CoreReceiver<PeerMessageTuple>,
        sender_retrieval_ext: CoreSender<OperationHandlerRetrievalCommand>,
        receiver_retrieval_ext: CoreReceiver<OperationHandlerRetrievalCommand>,
        local_sender: CoreSender<OperationHandlerPropagationCommand>,
        local_receiver: CoreReceiver<OperationHandlerPropagationCommand>,
        peer_cmd_sender: CoreSender<PeerManagementCmd>,
        core_metrics: CoreMetrics,
    ) -> Self {
        let operation_retrieval_thread = start_retrieval_thread(
            receiver_network,
            pool_controller,
            storage.clone_without_refs(),
            config.clone(),
            cache.clone(),
            active_connections.clone(),
            receiver_retrieval_ext,
            local_sender.clone(),
            peer_cmd_sender,
            core_metrics.clone(),
        );

        let operation_propagation_thread = start_propagation_thread(
            local_receiver,
            active_connections,
            config,
            cache,
            storage.clone_without_refs(),
            core_metrics,
        );
        Self {
            operation_retrieval_thread: Some((sender_retrieval_ext, operation_retrieval_thread)),
            operation_propagation_thread: Some((local_sender, operation_propagation_thread)),
        }
    }

    pub fn stop(&mut self) {
        if let Some((tx, thread)) = self.operation_retrieval_thread.take() {
            let _ = tx.send(OperationHandlerRetrievalCommand::Stop);
            thread.join().unwrap();
        }
        if let Some((tx, thread)) = self.operation_propagation_thread.take() {
            let _ = tx.send(OperationHandlerPropagationCommand::Stop);
            thread.join().unwrap();
        }
    }
}
