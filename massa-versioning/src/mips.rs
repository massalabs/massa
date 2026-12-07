#[allow(unused_imports)]
use std::collections::BTreeMap;

#[allow(unused_imports)]
use massa_time::MassaTime;

#[allow(unused_imports)]
use crate::versioning::{MipComponent, MipInfo, MipState};

/// `Execution` component version introduced by `MIP-0002-BugFix`.
/// Single source of truth for gating features bundled into that MIP.
pub const MIP_0002_EXECUTION_VERSION: u32 = 2;

/// `KeyPair` component version introduced by `MIP-0003-PostQuantum-Signatures`.
/// From this version, version 1 key pairs (ML-DSA-65) are accepted beside version 0 ones
/// (Ed25519): see `keypair_factory::accepted_keypair_versions`.
pub const MIP_0003_KEYPAIR_VERSION: u32 = 1;

#[cfg(not(feature = "test-exports"))]
pub fn get_mip_list() -> [(MipInfo, MipState); 3] {
    // When the MIPs becomes defined, e.g. when merged to main branch
    let defined_1 = MassaTime::from_utc_ymd_hms(2025, 5, 12, 10, 0, 0).unwrap(); // Monday 12th May 2025 10:00:00 UTC
    let defined_2 = MassaTime::from_utc_ymd_hms(2026, 10, 19, 10, 0, 0).unwrap(); // Monday 19th October 2026 10:00:00 UTC
                                                                                  // MIP-0003 dates are placeholders: they must be set when its release is scheduled
    let defined_3 = MassaTime::from_utc_ymd_hms(2027, 1, 11, 10, 0, 0).unwrap(); // Monday 11th January 2027 10:00:00 UTC

    let mip_list = [
        (
            MipInfo {
                name: "MIP-0001-DeferredCalls-And-Execution-BugFix".to_string(),
                version: 1,
                components: BTreeMap::from([
                    (MipComponent::Execution, 1),
                    (MipComponent::FinalState, 1),
                ]),
                start: MassaTime::from_utc_ymd_hms(2025, 5, 19, 10, 0, 0).unwrap(), // Monday 19th May 2025 10:00:00 UTC
                timeout: MassaTime::from_utc_ymd_hms(2025, 6, 19, 10, 0, 0).unwrap(), // Thursday 19th June 2025 10:00:00 UTC
                activation_delay: MassaTime::from_millis(7 * 24 * 60 * 60 * 1000),    // 7 days
            },
            MipState::new(defined_1),
        ),
        (
            MipInfo {
                name: "MIP-0002-BugFix".to_string(),
                version: 2,
                components: BTreeMap::from([
                    (MipComponent::Execution, MIP_0002_EXECUTION_VERSION),
                    (MipComponent::FinalState, 2),
                ]),
                start: MassaTime::from_utc_ymd_hms(2026, 10, 26, 10, 0, 0).unwrap(), // Monday 26th October 2026 10:00:00 UTC
                timeout: MassaTime::from_utc_ymd_hms(2026, 12, 31, 10, 0, 0).unwrap(), // Thursday 31st December 2026 10:00:00 UTC
                activation_delay: MassaTime::from_millis(7 * 24 * 60 * 60 * 1000), // 7 days -> earliest activation Monday 2nd November 2026 10:00:00 UTC
            },
            MipState::new(defined_2),
        ),
        (
            MipInfo {
                name: "MIP-0003-PostQuantum-Signatures".to_string(),
                version: 3,
                components: BTreeMap::from([(MipComponent::KeyPair, MIP_0003_KEYPAIR_VERSION)]),
                start: MassaTime::from_utc_ymd_hms(2027, 1, 18, 10, 0, 0).unwrap(), // Monday 18th January 2027 10:00:00 UTC
                timeout: MassaTime::from_utc_ymd_hms(2027, 4, 19, 10, 0, 0).unwrap(), // Monday 19th April 2027 10:00:00 UTC
                activation_delay: MassaTime::from_millis(7 * 24 * 60 * 60 * 1000), // 7 days -> earliest activation Monday 25th January 2027 10:00:00 UTC
            },
            MipState::new(defined_3),
        ),
    ];

    // debug!("MIP list: {:?}", mip_list);
    #[allow(clippy::let_and_return)]
    mip_list
}

#[cfg(feature = "test-exports")]
pub fn get_mip_list() -> [(MipInfo, MipState); 3] {
    use crate::{
        test_helpers::versioning_helpers::advance_state_until,
        versioning::{Active, ComponentState},
    };

    println!("Running with test-exports feature");

    let mip_info_1 = MipInfo {
        name: "MIP-0001-DeferredCalls-And-Execution-BugFix".to_string(),
        version: 1,
        components: BTreeMap::from([(MipComponent::Execution, 1), (MipComponent::FinalState, 1)]),
        start: MassaTime::from_millis(2),
        timeout: MassaTime::from_millis(10),
        activation_delay: MassaTime::from_millis(2),
    };
    let mip_state_1 = advance_state_until(
        ComponentState::Active(Active {
            at: MassaTime::from_millis(3),
        }),
        &mip_info_1,
    );

    let mip_info_2 = MipInfo {
        name: "MIP-0002-BugFix".to_string(),
        version: 2,
        components: BTreeMap::from([
            (MipComponent::Execution, MIP_0002_EXECUTION_VERSION),
            (MipComponent::FinalState, 2),
        ]),
        start: MassaTime::from_millis(12),
        timeout: MassaTime::from_millis(20),
        activation_delay: MassaTime::from_millis(2),
    };
    let mip_state_2 = advance_state_until(
        ComponentState::Active(Active {
            at: MassaTime::from_millis(13),
        }),
        &mip_info_2,
    );

    let mip_info_3 = MipInfo {
        name: "MIP-0003-PostQuantum-Signatures".to_string(),
        version: 3,
        components: BTreeMap::from([(MipComponent::KeyPair, MIP_0003_KEYPAIR_VERSION)]),
        start: MassaTime::from_millis(22),
        timeout: MassaTime::from_millis(30),
        activation_delay: MassaTime::from_millis(2),
    };
    let mip_state_3 = advance_state_until(
        ComponentState::Active(Active {
            at: MassaTime::from_millis(23),
        }),
        &mip_info_3,
    );

    let mip_list = [
        (mip_info_1, mip_state_1),
        (mip_info_2, mip_state_2),
        (mip_info_3, mip_state_3),
    ];

    println!("MIP list: {:?}", mip_list);
    #[allow(clippy::let_and_return)]
    mip_list
}
