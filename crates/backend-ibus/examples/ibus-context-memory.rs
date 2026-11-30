//! Measure proportional set size for 50 and 256 IBus adapters sharing one
//! validated 10,000-expansion generation. Run with:
//!
//! `cargo run --release -p wayexpand-backend-ibus --example ibus-context-memory`

use std::{fs, sync::Arc};
use wayexpand_backend_ibus::IbusEngineAdapter;
use wayexpand_core::{Config, OrganizationPolicy, ValidatedConfig};

fn pss_kib() -> std::io::Result<u64> {
    let contents = fs::read_to_string("/proc/self/smaps_rollup")?;
    contents
        .lines()
        .find_map(|line| {
            line.strip_prefix("Pss:")
                .and_then(|value| value.split_whitespace().next())
                .and_then(|value| value.parse().ok())
        })
        .ok_or_else(|| std::io::Error::other("Pss is absent from smaps_rollup"))
}

fn configuration() -> Config {
    let mut source = String::with_capacity(1_500_000);
    for index in 0..10_000 {
        source.push_str(&format!(
            "[[expansion]]\ntrigger = ';wx{index:05}'\nreplacement = 'value {index}'\n"
        ));
    }
    Config::parse(&source).expect("10,000-expansion configuration is valid")
}

fn measure_contexts(validated: &Arc<ValidatedConfig>, count: usize) -> std::io::Result<()> {
    let before = pss_kib()?;
    let contexts: Vec<_> = (0..count)
        .map(|_| {
            IbusEngineAdapter::with_validated_config(
                Arc::clone(validated),
                OrganizationPolicy::default(),
            )
        })
        .collect();
    let after = pss_kib()?;
    println!(
        "contexts={count} pss_before_kib={before} pss_after_kib={after} incremental_kib={} per_context_kib={:.1}",
        after.saturating_sub(before),
        after.saturating_sub(before) as f64 / count as f64,
    );
    drop(contexts);
    let after_drop = pss_kib()?;
    println!("contexts={count} pss_after_drop_kib={after_drop}");
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = configuration();
    let validated = Arc::new(config.validate_snapshot()?);
    println!("validated_generation_pss_kib={}", pss_kib()?);
    measure_contexts(&validated, 50)?;
    measure_contexts(&validated, 256)?;
    Ok(())
}
