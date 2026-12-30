use std::thread::JoinHandle;

use crossbeam::{channel::tick, select};
use massa_channel::{receiver::MassaReceiver, sender::MassaSender};
use massa_logging::massa_trace;
use massa_metrics::MassaMetrics;
use massa_models::{
    endorsement::SecureShareEndorsement,
    prehash::{CapacityAllocator, PreHashMap, PreHashSet},
    timeslots::get_block_slot_timestamp,
};
use massa_pool_exports::PoolController;
use massa_pos_exports::SelectorController;
use massa_protocol_exports::PeerId;
use massa_protocol_exports::{ProtocolConfig, ProtocolError};
use massa_serialization::{DeserializeError, Deserializer};
use massa_storage::Storage;
use massa_time::MassaTime;
use massa_versioning::versioning::MipStore;
use tracing::{debug, info, warn};

use crate::{
    handlers::{
        endorsement_handler::{is_endorsement_fresh, messages::EndorsementMessage},
        peer_handler::models::{PeerManagementCmd, PeerMessageTuple},
    },
    sig_verifier::verify_sigs_batch,
};

use super::{
    cache::SharedEndorsementCache,
    commands_propagation::EndorsementHandlerPropagationCommand,
    commands_retrieval::EndorsementHandlerRetrievalCommand,
    messages::{EndorsementMessageDeserializer, EndorsementMessageDeserializerArgs},
};

// protocol-endorsement-handler-retrieval
const THREAD_NAME: &str = "peh-retrieval";
static_assertions::const_assert!(THREAD_NAME.len() < 16);

pub struct RetrievalThread {
    receiver: MassaReceiver<PeerMessageTuple>,
    receiver_ext: MassaReceiver<EndorsementHandlerRetrievalCommand>,
    cache: SharedEndorsementCache,
    internal_sender: MassaSender<EndorsementHandlerPropagationCommand>,
    selector_controller: Box<dyn SelectorController>,
    pool_controller: Box<dyn PoolController>,
    config: ProtocolConfig,
    storage: Storage,
    peer_cmd_sender: MassaSender<PeerManagementCmd>,
    mip_store: MipStore,
    metrics: MassaMetrics,
    endorsement_message_deserializer: EndorsementMessageDeserializer,
}

impl RetrievalThread {
    fn run(&mut self) {
        // regular interval ticks for metrics
        let tick_metrics = tick(self.metrics.tick_delay);

        loop {
            select! {
                recv(self.receiver) -> msg => {
                    self.receiver.update_metrics();
                    match msg {
                        Ok((peer_id, message)) => self.process_message(peer_id, message),
                        Err(_) => {
                            info!("Stop endorsement retrieval thread");
                            return;
                        }
                    }
                },
                recv(self.receiver_ext) -> msg => {
                    self.receiver_ext.update_metrics();
                    match msg {
                        Ok(msg) => {
                            match msg {
                                EndorsementHandlerRetrievalCommand::Stop => {
                                    info!("Stop endorsement retrieval thread");
                                    return;
                                }
                            }
                        }
                        Err(_) => {
                            info!("Stop endorsement retrieval thread");
                            return;
                        }
                    }
                },
                recv(tick_metrics) -> _ => {
                    // update metrics
                    let cache_lock = self.cache.read();
                    let count = cache_lock
                        .endorsements_known_by_peer
                        .values()
                        .map(|v| v.len())
                        .sum();
                    self.metrics
                        .set_endorsements_cache_metrics(cache_lock.checked_endorsements.len(), count);
                }
            }
        }
    }

    /// Process incoming message
    fn process_message(&mut self, peer_id: PeerId, message: Vec<u8>) {
        let (rest, message) = match self
            .endorsement_message_deserializer
            .deserialize::<DeserializeError>(&message)
        {
            Ok((rest, message)) => (rest, message),
            Err(err) => {
                debug!(
                    "Error while deserializing message from peer {} err: {:?}",
                    peer_id, err
                );
                return;
            }
        };
        if !rest.is_empty() {
            // A compliant peer never sends trailing bytes, so ban the sender.
            warn!(
                "peer {} sent an endorsement message with {} unexpected trailing byte(s); banning it",
                peer_id,
                rest.len()
            );
            if let Err(err) = self.ban_peer(&peer_id) {
                warn!("Error while banning peer {} err: {:?}", peer_id, err);
            }
            return;
        }
        match message {
            EndorsementMessage::Endorsements(endorsements) => {
                debug!("Received endorsement message: Endorsement from {}", peer_id);
                // Discard endorsements that are already too old to be useful before doing
                // any expensive work on them (signature verification, PoS draw lookup):
                // otherwise a peer could replay arbitrary amounts of old endorsements
                // to make us burn CPU, cycling through IDs faster than the
                // `checked_endorsements` cache can remember them.
                let now = MassaTime::now();
                let endorsements: Vec<_> = endorsements
                    .into_iter()
                    .filter(|endorsement| is_endorsement_fresh(endorsement, &self.config, now))
                    .collect();
                if endorsements.is_empty() {
                    return;
                }
                if let Err(err) = note_endorsements_from_peer(
                    endorsements,
                    &peer_id,
                    &self.cache,
                    self.selector_controller.as_ref(),
                    &self.storage,
                    &self.config,
                    &self.internal_sender,
                    self.pool_controller.as_mut(),
                    &self.mip_store,
                ) {
                    warn!(
                        "peer {} sent us critically incorrect endorsements, \
                        which may be an attack attempt by the remote node or a \
                        loss of sync between us and the remote node. Err = {}",
                        peer_id, err
                    );
                    if let Err(err) = self.ban_peer(&peer_id) {
                        warn!("Error while banning peer {} err: {:?}", peer_id, err);
                    }
                }
            }
        }
    }

    /// send a ban peer command to the peer handler
    fn ban_peer(&mut self, peer_id: &PeerId) -> Result<(), ProtocolError> {
        massa_trace!("ban node from retrieval thread", { "peer_id": peer_id.to_string() });
        self.peer_cmd_sender
            .try_send(PeerManagementCmd::Ban(vec![*peer_id]))
            .map_err(|err| ProtocolError::SendError(err.to_string()))
    }
}

/// Note endorsements coming from a given node,
/// and propagate them when they were received outside of a header.
///
/// Caches knowledge of valid ones.
///
/// Returns an error if the peer must be banned.
///
/// Checks performed:
/// - Valid signature.
/// - Key pair version accepted at the endorsement slot (peer offense if it is not).
/// - Endorsement slot not too far in the future (peer offense if it is).
/// - The creator is the endorser drawn for the endorsement's `(slot, index)` pair, when the draws
///   of that slot are locally available.
/// - At most `MAX_ENDORSEMENTS_PER_SLOT_INDEX` distinct endorsements are noted for a given draw,
///   so that an equivocating endorser cannot have us relay unlimited variants of its endorsement.
#[allow(clippy::too_many_arguments)]
pub(crate) fn note_endorsements_from_peer(
    endorsements: Vec<SecureShareEndorsement>,
    from_peer_id: &PeerId,
    cache: &SharedEndorsementCache,
    selector_controller: &dyn SelectorController,
    storage: &Storage,
    config: &ProtocolConfig,
    endorsement_propagation_sender: &MassaSender<EndorsementHandlerPropagationCommand>,
    pool_controller: &mut dyn PoolController,
    mip_store: &MipStore,
) -> Result<(), ProtocolError> {
    let mut new_endorsements = PreHashMap::with_capacity(endorsements.len());
    let mut all_endorsement_ids = PreHashSet::with_capacity(endorsements.len());

    // cache check
    {
        let cache_read = cache.read();
        for endorsement in endorsements.into_iter() {
            let endorsement_id = endorsement.id;
            all_endorsement_ids.insert(endorsement_id);

            // only consider the endorsement as new if we have not already checked it
            if cache_read
                .checked_endorsements
                .peek(&endorsement_id)
                .is_none()
            {
                new_endorsements.insert(endorsement_id, endorsement);
            }
        }
    }

    // Batch signature verification (chain-scoped signed-hash layout).
    let sig_batch = new_endorsements
        .values()
        .map(|endorsement| {
            (
                endorsement.compute_signed_hash(config.chain_id),
                endorsement.signature.clone(),
                endorsement.content_creator_pub_key.clone(),
            )
        })
        .collect::<Vec<_>>();
    verify_sigs_batch(&sig_batch)?;

    let now = MassaTime::now();

    // Check the endorsement slots and the PoS draws.
    //
    // An endorsement is created at its own slot, so its slot can only be as far ahead of our clock
    // as the propagation window, plus one period of tolerance for clock drift. Beyond that the
    // endorsement is invalid whatever our local state is, and propagating it would amplify it, so we
    // fail the whole batch and the caller bans the peer.
    //
    // Endorsements that are too old, and endorsements whose cycle draws are not available locally,
    // are only dropped: both cases happen to honest peers (respectively a slow propagation and a
    // selector of ours that has not caught up yet). They are not marked as checked either, so that
    // they get validated again if we see them later.
    let slot_acceptance_margin = config
        .max_endorsements_propagation_time
        .saturating_add(config.t0);
    let mut unchecked_endorsements = PreHashSet::with_capacity(new_endorsements.len());
    for (endorsement_id, endorsement) in new_endorsements.iter() {
        let slot = endorsement.content.slot;
        let slot_timestamp = get_block_slot_timestamp(
            config.thread_count,
            config.t0,
            config.genesis_timestamp,
            slot,
        )
        .map_err(|err| {
            ProtocolError::GeneralProtocolError(format!(
                "Endorsement slot {} does not have a valid timestamp: {}",
                slot, err
            ))
        })?;
        // The key pair version of an endorsement must be accepted at its slot. This does not
        // depend on our clock: an endorsement that fails it is invalid for every node.
        if !mip_store.is_keypair_version_accepted_at(endorsement.keypair_version(), slot_timestamp)
        {
            return Err(ProtocolError::GeneralProtocolError(format!(
                "Endorsement key pair version {} is not accepted at slot {}",
                endorsement.keypair_version(),
                slot
            )));
        }
        if slot_timestamp > now.saturating_add(slot_acceptance_margin) {
            return Err(ProtocolError::GeneralProtocolError(format!(
                "Endorsement slot {} is too far in the future",
                slot
            )));
        }
        if slot_timestamp.saturating_add(slot_acceptance_margin) < now {
            debug!(
                "Ignoring endorsement {} from peer {}: its slot {} is too old",
                endorsement_id, from_peer_id, slot
            );
            unchecked_endorsements.insert(*endorsement_id);
            continue;
        }

        let selection = match selector_controller.get_selection(slot) {
            Ok(selection) => selection.endorsements,
            Err(err) => {
                debug!(
                    "Could not check the PoS draws of endorsement {} at slot {} because our local \
                    selector is not ready: {}. Ignoring it without banning peer {}.",
                    endorsement_id, slot, err, from_peer_id
                );
                unchecked_endorsements.insert(*endorsement_id);
                continue;
            }
        };
        let Some(address) = selection.get(endorsement.content.index as usize) else {
            return Err(ProtocolError::GeneralProtocolError(format!(
                "No selection on slot {} for index {}",
                slot, endorsement.content.index
            )));
        };
        if address != &endorsement.content_creator_address {
            return Err(ProtocolError::GeneralProtocolError(format!(
                "Invalid endorsement producer selection: expected address {}, got {}",
                address, endorsement.content_creator_address
            )));
        }
    }
    new_endorsements.retain(|endorsement_id, _| !unchecked_endorsements.contains(endorsement_id));

    // From there we note new endorsements and propagate them

    // Filter out endorsements if they are too old (max age of the inclusion slot: `max_endorsements_propagation_time`)
    new_endorsements.retain(|_id, endorsement| is_endorsement_fresh(endorsement, config, now));

    {
        let mut cache_write = cache.write();

        // add to the cache of endorsements we have checked
        for endorsement_id in all_endorsement_ids
            .iter()
            .filter(|endorsement_id| !unchecked_endorsements.contains(endorsement_id))
        {
            cache_write.insert_checked_endorsement(*endorsement_id);
        }

        // add to the cache of endorsements known by the source node
        cache_write.insert_peer_known_endorsements(
            from_peer_id,
            &all_endorsement_ids.iter().copied().collect::<Vec<_>>(),
        );

        // Drop conflicting endorsements beyond the per-draw bound. Nothing here constrains the
        // endorsed block, so the drawn endorser of a `(slot, index)` pair can sign arbitrarily many
        // valid endorsements differing only by that field, each with its own id: without this bound
        // they would all be treated as new data, noted and gossiped further. We keep a few variants
        // so the denunciation pool still gets to see the equivocation, and silently ignore the
        // rest: equivocating is denounceable, not a reason to ban the peer that relayed it to us.
        new_endorsements.retain(|id, endorsement| {
            let accepted = cache_write.register_draw_endorsement(
                endorsement.content.slot,
                endorsement.content.index,
                *id,
            );
            if !accepted {
                debug!(
                    "ignoring endorsement {} from peer {}: too many conflicting endorsements for the draw at slot {} index {}",
                    id, from_peer_id, endorsement.content.slot, endorsement.content.index
                );
            }
            accepted
        });
    }

    if new_endorsements.is_empty() {
        // no endorsements to note or propagate
        return Ok(());
    }

    // Store new endorsements
    let mut endorsement_store = storage.clone_without_refs();
    endorsement_store.store_endorsements(new_endorsements.into_values().collect());

    // Propagate to other peers
    if let Err(err) = endorsement_propagation_sender.try_send(
        EndorsementHandlerPropagationCommand::PropagateEndorsements(endorsement_store.clone()),
    ) {
        warn!(
            "Failed to send from retrieval thread of endorsement handler to propagation: {:?}",
            err
        );
    }

    // Add to pool
    pool_controller.add_endorsements(endorsement_store);

    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn start_retrieval_thread(
    receiver: MassaReceiver<PeerMessageTuple>,
    receiver_ext: MassaReceiver<EndorsementHandlerRetrievalCommand>,
    internal_sender: MassaSender<EndorsementHandlerPropagationCommand>,
    peer_cmd_sender: MassaSender<PeerManagementCmd>,
    cache: SharedEndorsementCache,
    selector_controller: Box<dyn SelectorController>,
    pool_controller: Box<dyn PoolController>,
    config: ProtocolConfig,
    storage: Storage,
    mip_store: MipStore,
    metrics: MassaMetrics,
) -> JoinHandle<()> {
    let endorsement_message_deserializer =
        EndorsementMessageDeserializer::new(EndorsementMessageDeserializerArgs {
            thread_count: config.thread_count,
            max_length_endorsements: config.max_endorsements_per_message,
            endorsement_count: config.endorsement_count,
            chain_id: config.chain_id,
        });
    std::thread::Builder::new()
        .name(THREAD_NAME.to_string())
        .spawn(move || {
            let mut retrieval_thread = RetrievalThread {
                receiver,
                receiver_ext,
                peer_cmd_sender,
                cache,
                internal_sender,
                selector_controller,
                pool_controller,
                config,
                storage,
                mip_store,
                metrics,
                endorsement_message_deserializer,
            };
            retrieval_thread.run();
        })
        .expect("OS failed to start endorsement retrieval thread")
}
