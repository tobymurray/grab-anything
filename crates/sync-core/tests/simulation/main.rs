//! Devices with one or two tabs each, driven at random against the real backend.
//!
//! `SYNC_SIM_CASES` sets the number of cases and `SYNC_SIM_SEED` the seed, which fixes the cases.

mod device;
mod found;
mod server;
mod world;

use proptest::{prelude::*, test_runner::RngSeed};
use server::Trouble;
use world::{Edit, Field, Step, Wait, World};

const MAX_DEVICES: u8 = 3;

fn from_env(name: &str, default: u32) -> u32 {
    std::env::var(name).map_or(default, |v| {
        v.parse().unwrap_or_else(|_| panic!("{name} is not a number"))
    })
}

fn config() -> ProptestConfig {
    ProptestConfig {
        cases: from_env("SYNC_SIM_CASES", 400),
        rng_seed: RngSeed::Fixed(from_env("SYNC_SIM_SEED", 1).into()),
        failure_persistence: None,
        max_shrink_iters: 20_000,
        ..ProptestConfig::default()
    }
}

fn run(devices: u8, steps: &[Step]) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async { World::new(devices).await.run(steps).await })
}

fn edit() -> impl Strategy<Value = Edit> {
    let field = prop_oneof![
        Just(Field::Title),
        Just(Field::Completed),
        Just(Field::Notes),
        Just(Field::Position),
    ];
    prop_oneof![
        2 => Just(Edit::AddList),
        2 => any::<u8>().prop_map(Edit::RenameList),
        1 => any::<u8>().prop_map(Edit::DeleteList),
        4 => any::<u8>().prop_map(Edit::AddItem),
        6 => (any::<u8>(), field).prop_map(|(n, f)| Edit::Set(n, f)),
        2 => any::<u8>().prop_map(Edit::DeleteItem),
        1 => any::<u8>().prop_map(Edit::Unacceptable),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    let (device, tab) = (0..MAX_DEVICES, 0..2u8);
    let at = (device.clone(), tab);
    let what = prop::sample::select(vec![
        Wait::Load,
        Wait::Disk,
        Wait::Timer,
        Wait::Connect,
        Wait::ServerReads,
        Wait::Frame,
        Wait::Request,
        Wait::Answer,
    ]);
    prop_oneof![
        24 => (at.clone(), edit()).prop_map(|((device, tab), edit)| Step::Edit { device, tab, edit }),
        6 => (device.clone(), any::<u8>()).prop_map(|(device, list)| Step::Join { device, list }),
        2 => (device.clone(), any::<u8>()).prop_map(|(device, list)| Step::Revoke { device, list }),
        2 => device.clone().prop_map(Step::Offline),
        2 => device.clone().prop_map(Step::Online),
        3 => (device.clone(), prop_oneof![-60_000..60_000i32, -50..50i32])
            .prop_map(|(device, by_ms)| Step::Clock { device, by_ms }),
        2 => device.prop_map(Step::OpenTab),
        1 => at.clone().prop_map(|(device, tab)| Step::CloseTab { device, tab }),
        3 => (at.clone(), 0..4u8).prop_map(|((device, tab), saved)| Step::Reload { device, tab, saved }),
        40 => (at.clone(), what, 1..4u8).prop_map(|((device, tab), what, events)| Step::Run { device, tab, what, events }),
        14 => at.clone().prop_map(|(device, tab)| Step::CatchUp { device, tab }),
        2 => at.clone().prop_map(|(device, tab)| Step::LoseRequest { device, tab }),
        3 => (at.clone(), 0..3u8).prop_map(|((device, tab), lost)| Step::Disconnect { device, tab, lost }),
        1 => (at, 1..4u8).prop_map(|((device, tab), missed)| Step::Overflow { device, tab, missed }),
        2 => prop_oneof![
            Just(Trouble::Database),
            prop::sample::select(vec![400, 403, 404, 409, 410, 413, 422, 502]).prop_map(Trouble::Proxy),
        ]
        .prop_map(Step::Trouble),
        3 => Just(Step::Recover),
        2 => prop_oneof![Just(1u8), Just(31u8)].prop_map(|days| Step::Compact { days }),
    ]
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn devices_agree_and_lose_nothing(
        devices in 2..=MAX_DEVICES,
        shared in any::<bool>(),
        steps in prop::collection::vec(step(), 1..100),
    ) {
        let start = if shared { found::shared_list() } else { vec![] };
        run(devices, &[start, steps].concat()).map_err(TestCaseError::fail)?;
    }
}
