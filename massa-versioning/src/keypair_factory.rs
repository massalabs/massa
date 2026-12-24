use std::ops::RangeInclusive;

use massa_models::operation::SecureShareOperation;
use massa_signature::{KeyPair, PublicKey};
use massa_time::MassaTime;

use crate::{
    versioning::{MipComponent, MipStore},
    versioning_factory::{FactoryError, FactoryStrategy, VersioningFactory},
};

/// Key pair versions (of public keys and of signatures) accepted under a version of the
/// `KeyPair` MIP component.
///
/// | `KeyPair` component | accepted key pair versions |
/// |---------------------|----------------------------|
/// | 0                   | 0 (Ed25519)                |
/// | 1 (MIP-0003)        | 0 and 1 (ML-DSA-65)        |
///
/// This table alone decides which versions are accepted. A MIP that stops accepting a
/// version (for instance version 0, at a deadline) bumps the `KeyPair` component and adds
/// its row here.
pub fn accepted_keypair_versions(keypair_component_version: u32) -> RangeInclusive<u64> {
    match keypair_component_version {
        0 => 0..=0,
        _ => 0..=1,
    }
}

/// Whether the public keys of version `keypair_version` are recorded in the on-chain public
/// key registry (see `massa_models::public_key_registry`) under a version of the `KeyPair`
/// MIP component.
///
/// | `KeyPair` component | registered key pair versions |
/// |---------------------|------------------------------|
/// | 0                   | none: there is no registry   |
/// | 1 (MIP-0003)        | 1 (ML-DSA-65)                |
///
/// A registered version is an accepted version. A version 0 key is as small as a reference to
/// it and is not registered.
pub fn is_keypair_version_registered(keypair_component_version: u32, keypair_version: u64) -> bool {
    match keypair_component_version {
        0 => false,
        _ => keypair_version == 1,
    }
}

impl MipStore {
    /// Whether an object dated `ts` may carry public keys and signatures of version
    /// `keypair_version`.
    ///
    /// For an object that belongs to a slot (a block header and all it contains, an
    /// endorsement, an operation included in a block), `ts` must be the timestamp of that
    /// slot: all nodes then agree on the answer, whenever they process the object.
    ///
    /// A reference to the public key registry is not of an accepted version: an object whose
    /// creator is given by reference is refused, unless it is an operation (see
    /// [`Self::is_operation_keypair_accepted_at`]).
    pub fn is_keypair_version_accepted_at(&self, keypair_version: u64, ts: MassaTime) -> bool {
        let component_version = self.get_latest_component_version_at(&MipComponent::KeyPair, ts);
        accepted_keypair_versions(component_version).contains(&keypair_version)
    }

    /// Whether the public keys of version `keypair_version` are recorded in the on-chain
    /// public key registry by the operations executed at a slot of timestamp `ts`.
    pub fn is_keypair_version_registered_at(&self, keypair_version: u64, ts: MassaTime) -> bool {
        let component_version = self.get_latest_component_version_at(&MipComponent::KeyPair, ts);
        is_keypair_version_registered(component_version, keypair_version)
    }

    /// Whether the on-chain public key registry exists at a slot of timestamp `ts`: whether
    /// the public keys of an accepted version are recorded in it.
    pub fn is_public_key_registry_active_at(&self, ts: MassaTime) -> bool {
        let component_version = self.get_latest_component_version_at(&MipComponent::KeyPair, ts);
        accepted_keypair_versions(component_version)
            .any(|version| is_keypair_version_registered(component_version, version))
    }

    /// Whether an operation dated `ts` (see [`Self::is_keypair_version_accepted_at`]) may give
    /// the public key of its creator in the form of `public_key`:
    ///
    /// * the key itself, of an accepted version;
    /// * or, once the on-chain public key registry exists, a reference to the key in the
    ///   registry. Whether the key is registered is not checked here.
    ///
    /// The id of an operation commits to this form, and not to its signature: only this check
    /// can tell that a block is invalid because of the key pair of one of its operations.
    pub fn is_operation_public_key_accepted_at(
        &self,
        public_key: &PublicKey,
        ts: MassaTime,
    ) -> bool {
        if public_key.is_registry_reference() {
            self.is_public_key_registry_active_at(ts)
        } else {
            self.is_keypair_version_accepted_at(public_key.get_version(), ts)
        }
    }

    /// Whether an operation dated `ts` carries an accepted form of the public key of its
    /// creator (see [`Self::is_operation_public_key_accepted_at`]) and a signature that can
    /// be verified against that key:
    ///
    /// * with the key itself, a signature of the version of the key;
    /// * with a reference to the registry, a signature of a version whose keys are registered.
    ///
    /// A signature of any other version can never be verified: the operation is refused as a
    /// wrong signature.
    pub fn is_operation_keypair_accepted_at(
        &self,
        operation: &SecureShareOperation,
        ts: MassaTime,
    ) -> bool {
        if !self.is_operation_public_key_accepted_at(&operation.content_creator_pub_key, ts) {
            return false;
        }
        let signature_version = operation.signature.get_version();
        if operation.content_creator_pub_key.is_registry_reference() {
            self.is_keypair_version_registered_at(signature_version, ts)
        } else {
            signature_version == operation.content_creator_pub_key.get_version()
        }
    }
}

#[derive(Clone)]
pub struct KeyPairFactory {
    pub mip_store: MipStore,
}

impl VersioningFactory for KeyPairFactory {
    type Output = KeyPair;
    type Error = FactoryError;
    type Arguments = ();

    fn get_component() -> MipComponent {
        MipComponent::KeyPair
    }

    fn get_versioning_store(&self) -> MipStore {
        self.mip_store.clone()
    }

    fn create(
        &self,
        _args: &Self::Arguments,
        strategy: FactoryStrategy,
    ) -> Result<Self::Output, Self::Error> {
        let version = self.get_component_version_with_strategy(strategy)?;

        // the newest key pair version accepted under this version of the component
        let output = KeyPair::generate(*accepted_keypair_versions(version).end())
            .map_err(|_| FactoryError::UnimplementedVersion(version))?;

        Ok(output)
    }
}

#[cfg(test)]
mod test {
    use super::*;

    use std::collections::BTreeMap;

    use num::rational::Ratio;

    use massa_models::address::Address;
    use massa_models::amount::Amount;
    use massa_models::operation::{Operation, OperationSerializer, OperationType};
    use massa_models::secure_share::SecureShareContent;
    use massa_signature::PUBLIC_KEY_REGISTRY_REFERENCE_VERSION;

    use crate::mips::MIP_0003_KEYPAIR_VERSION;
    use crate::test_helpers::versioning_helpers::advance_state_until;
    use crate::versioning::{Active, ComponentState, MipInfo, MipState, MipStatsConfig};

    fn mip_stats_config() -> MipStatsConfig {
        MipStatsConfig {
            block_count_considered: 10,
            warn_announced_version_ratio: Ratio::new_raw(30, 100),
        }
    }

    /// A MIP that bumps the `KeyPair` component as MIP-0003 does: start at 1000, timeout at
    /// 2000, activation delay of 100.
    fn keypair_mip_info() -> MipInfo {
        MipInfo {
            name: "MIP-0003-PostQuantum-Signatures".to_string(),
            version: 3,
            components: BTreeMap::from([(MipComponent::KeyPair, MIP_0003_KEYPAIR_VERSION)]),
            start: MassaTime::from_millis(1000),
            timeout: MassaTime::from_millis(2000),
            activation_delay: MassaTime::from_millis(100),
        }
    }

    #[test]
    fn test_accepted_keypair_versions() {
        // before MIP-0003: Ed25519 only
        assert_eq!(accepted_keypair_versions(0), 0..=0);
        // from MIP-0003: Ed25519 and ML-DSA-65
        assert_eq!(accepted_keypair_versions(MIP_0003_KEYPAIR_VERSION), 0..=1);
        // every accepted version can be generated, no other version can
        for version in accepted_keypair_versions(MIP_0003_KEYPAIR_VERSION) {
            assert_eq!(KeyPair::generate(version).unwrap().get_version(), version);
        }
        assert!(KeyPair::generate(2).is_err());
    }

    #[test]
    fn test_registered_keypair_versions() {
        // before MIP-0003: no registry
        for version in [0, 1, 2, PUBLIC_KEY_REGISTRY_REFERENCE_VERSION] {
            assert!(!is_keypair_version_registered(0, version));
        }
        // from MIP-0003: the ML-DSA-65 keys, not the Ed25519 keys
        assert!(!is_keypair_version_registered(MIP_0003_KEYPAIR_VERSION, 0));
        assert!(is_keypair_version_registered(MIP_0003_KEYPAIR_VERSION, 1));
        assert!(!is_keypair_version_registered(MIP_0003_KEYPAIR_VERSION, 2));
        // a registered version is an accepted version, a reference is neither
        for component_version in [0, MIP_0003_KEYPAIR_VERSION] {
            for version in 0..=PUBLIC_KEY_REGISTRY_REFERENCE_VERSION {
                assert!(
                    !is_keypair_version_registered(component_version, version)
                        || accepted_keypair_versions(component_version).contains(&version)
                );
            }
            assert!(!accepted_keypair_versions(component_version)
                .contains(&PUBLIC_KEY_REGISTRY_REFERENCE_VERSION));
            assert!(!is_keypair_version_registered(
                component_version,
                PUBLIC_KEY_REGISTRY_REFERENCE_VERSION
            ));
        }
    }

    /// A transaction signed with a key pair of version `keypair_version`, which carries the
    /// public key of its creator or a reference to it
    fn operation(keypair_version: u64, by_reference: bool) -> SecureShareOperation {
        let keypair = KeyPair::generate(keypair_version).unwrap();
        let content = Operation {
            fee: Amount::default(),
            op: OperationType::Transaction {
                recipient_address: Address::from_public_key(&keypair.get_public_key()),
                amount: Amount::default(),
            },
            expire_period: 50,
        };
        if by_reference {
            content
                .new_verifiable_by_registry_reference(OperationSerializer::new(), &keypair, 77)
                .unwrap()
        } else {
            Operation::new_verifiable(content, OperationSerializer::new(), &keypair, 77).unwrap()
        }
    }

    #[test]
    fn test_operation_keypair_accepted_from_the_activation_of_the_mip() {
        let v0 = operation(0, false);
        let v1 = operation(1, false);
        let v0_by_reference = operation(0, true);
        let v1_by_reference = operation(1, true);

        // a node that was not updated would not even parse them: here, a store without the MIP
        let store = MipStore::try_from(([], mip_stats_config())).unwrap();
        for ts in [0, 1000, 1_000_000] {
            let ts = MassaTime::from_millis(ts);
            assert!(store.is_operation_keypair_accepted_at(&v0, ts));
            assert!(!store.is_operation_keypair_accepted_at(&v1, ts));
            assert!(!store.is_operation_keypair_accepted_at(&v0_by_reference, ts));
            assert!(!store.is_operation_keypair_accepted_at(&v1_by_reference, ts));
            assert!(!store.is_keypair_version_registered_at(1, ts));
            assert!(!store.is_public_key_registry_active_at(ts));
            for (operation, accepted) in [(&v0, true), (&v1, false), (&v1_by_reference, false)] {
                assert_eq!(
                    store.is_operation_public_key_accepted_at(
                        &operation.content_creator_pub_key,
                        ts
                    ),
                    accepted
                );
            }
        }

        // same boundary as the key pair versions: active for the timestamps after 1102
        let mip_info = keypair_mip_info();
        let first_active_ts = MassaTime::from_millis(1103);
        for state in [
            advance_state_until(
                ComponentState::locked_in(MassaTime::from_millis(0)),
                &mip_info,
            ),
            advance_state_until(
                ComponentState::Active(Active {
                    at: first_active_ts,
                }),
                &mip_info,
            ),
        ] {
            let store =
                MipStore::try_from(([(mip_info.clone(), state)], mip_stats_config())).unwrap();
            for ts in [0, 1000, 1002, 1102] {
                let ts = MassaTime::from_millis(ts);
                assert!(store.is_operation_keypair_accepted_at(&v0, ts));
                assert!(!store.is_operation_keypair_accepted_at(&v1, ts));
                assert!(!store.is_operation_keypair_accepted_at(&v0_by_reference, ts));
                assert!(!store.is_operation_keypair_accepted_at(&v1_by_reference, ts));
                assert!(!store.is_keypair_version_registered_at(1, ts));
                assert!(!store.is_public_key_registry_active_at(ts));
            }
            for ts in [first_active_ts, MassaTime::from_millis(1_000_000)] {
                assert!(store.is_public_key_registry_active_at(ts));
                assert!(store.is_operation_keypair_accepted_at(&v0, ts));
                assert!(store.is_operation_keypair_accepted_at(&v1, ts));
                // a version 0 key is never registered: no reference to it
                assert!(!store.is_operation_keypair_accepted_at(&v0_by_reference, ts));
                assert!(store.is_operation_keypair_accepted_at(&v1_by_reference, ts));
                assert!(!store.is_keypair_version_registered_at(0, ts));
                assert!(store.is_keypair_version_registered_at(1, ts));
                // the reference is not a key pair version: outside of operations, an object
                // whose creator is given by reference is refused
                assert!(
                    !store.is_keypair_version_accepted_at(v1_by_reference.keypair_version(), ts)
                );
            }

            // The form of the public key is accepted or not whatever the signature. A
            // signature of another version than the key, or of a version that is not
            // registered with a reference, is never accepted.
            for ts in [MassaTime::from_millis(1102), first_active_ts] {
                let active = ts == first_active_ts;
                let mut v0_signed_v1 = v0.clone();
                v0_signed_v1.signature = v1.signature.clone();
                assert!(store.is_operation_public_key_accepted_at(
                    &v0_signed_v1.content_creator_pub_key,
                    ts
                ));
                assert!(!store.is_operation_keypair_accepted_at(&v0_signed_v1, ts));

                let mut v1_signed_v0 = v1.clone();
                v1_signed_v0.signature = v0.signature.clone();
                assert_eq!(
                    store.is_operation_public_key_accepted_at(
                        &v1_signed_v0.content_creator_pub_key,
                        ts
                    ),
                    active
                );
                assert!(!store.is_operation_keypair_accepted_at(&v1_signed_v0, ts));

                // the reference form is accepted for both, the version 0 signature is not
                for by_reference in [&v0_by_reference, &v1_by_reference] {
                    assert_eq!(
                        store.is_operation_public_key_accepted_at(
                            &by_reference.content_creator_pub_key,
                            ts
                        ),
                        active
                    );
                }
            }
        }
    }

    #[test]
    fn test_keypair_version_not_accepted_without_the_mip() {
        // a store that does not know the MIP: a node that was not updated
        let store = MipStore::try_from(([], mip_stats_config())).unwrap();
        for ts in [0, 1000, 1_000_000] {
            let ts = MassaTime::from_millis(ts);
            assert!(store.is_keypair_version_accepted_at(0, ts));
            assert!(!store.is_keypair_version_accepted_at(1, ts));
        }
    }

    #[test]
    fn test_keypair_version_not_accepted_before_the_mip_is_locked_in() {
        // the MIP is known but only defined, then only started: version 1 is not accepted,
        // whatever the time asked for
        let mip_info = keypair_mip_info();
        for state in [
            MipState::new(MassaTime::from_millis(900)),
            advance_state_until(ComponentState::started(Default::default()), &mip_info),
        ] {
            let store =
                MipStore::try_from(([(mip_info.clone(), state)], mip_stats_config())).unwrap();
            for ts in [0, 999, 1500, 2500, 1_000_000] {
                let ts = MassaTime::from_millis(ts);
                assert!(store.is_keypair_version_accepted_at(0, ts));
                assert!(!store.is_keypair_version_accepted_at(1, ts));
            }
        }
    }

    #[test]
    fn test_keypair_version_accepted_from_the_activation_of_the_mip() {
        // The helper locks the MIP in at start + 2 = 1002. With an activation delay of 100,
        // the MIP is active for the timestamps after 1102. A store that is still locked in
        // (it has not yet processed a final slot past the activation) and a store that is
        // already active must give the same answers.
        let mip_info = keypair_mip_info();
        let first_active_ts = MassaTime::from_millis(1103);
        for state in [
            advance_state_until(
                ComponentState::locked_in(MassaTime::from_millis(0)),
                &mip_info,
            ),
            advance_state_until(
                ComponentState::Active(Active {
                    at: first_active_ts,
                }),
                &mip_info,
            ),
        ] {
            let store =
                MipStore::try_from(([(mip_info.clone(), state)], mip_stats_config())).unwrap();

            // version 0 is accepted at any time
            for ts in [0, 1102, 1103, 1_000_000] {
                assert!(store.is_keypair_version_accepted_at(0, MassaTime::from_millis(ts)));
            }
            // version 1 is accepted for the slots after the activation, and never for
            // earlier slots, even when they are processed after the activation
            for ts in [0, 1000, 1002, 1102] {
                assert!(!store.is_keypair_version_accepted_at(1, MassaTime::from_millis(ts)));
            }
            assert!(store.is_keypair_version_accepted_at(1, first_active_ts));
            assert!(store.is_keypair_version_accepted_at(1, MassaTime::from_millis(1_000_000)));
            // an unknown version is never accepted
            assert!(!store.is_keypair_version_accepted_at(2, MassaTime::from_millis(1_000_000)));

            // the factory creates the newest version accepted at a given time
            let factory = KeyPairFactory { mip_store: store };
            let before = factory
                .create(&(), FactoryStrategy::At(MassaTime::from_millis(1102)))
                .unwrap();
            assert_eq!(before.get_version(), 0);
            let after = factory
                .create(&(), FactoryStrategy::At(first_active_ts))
                .unwrap();
            assert_eq!(after.get_version(), 1);
        }
    }
}
