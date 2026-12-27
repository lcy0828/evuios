//! The car table this version of EvuiOS comes with. The plugin carries the same one.

use std::sync::LazyLock;

use evpkg_spec::CarTable;

static BUILTIN: LazyLock<CarTable> =
    LazyLock::new(|| serde_json::from_str(include_str!("../../../qtcar-bridge/car_table.json")).expect("checked by a test"));

pub fn builtin() -> &'static CarTable {
    &BUILTIN
}

/// `qtcar-bridge/car_table.gen.hpp`.
pub fn header() -> String {
    format!(
        "#pragma once\n// Generated from car_table.json by `cargo run -p evuios-vehicle --example car_table`. Do not edit.\n\n\
         namespace evuios::qtcar {{\n\nconstexpr const char* kBuiltinCarTable = R\"table({})table\";\n\n}}  // namespace evuios::qtcar\n",
        BUILTIN.lines()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_sound_and_everything_made_from_it_is_current() {
        builtin().check().unwrap();
        for a in builtin().cars.iter().flat_map(|c| c.acts.keys()) {
            assert!(evuios_api::body_action(a).is_some(), "{a}");
        }
        assert_eq!(include_str!("../../../qtcar-bridge/car_table.gen.hpp"), header(), "run: cargo run -p evuios-vehicle --example car_table");
        let all: Vec<&str> = builtin().cars.iter().flat_map(|c| &c.firmware).map(String::as_str).collect();
        let line = format!("\nPLUGIN_FIRMWARE=\"{}\"\n", all.join(" "));
        assert!(include_str!("../../../scripts/evuios.sh").contains(&line), "scripts/evuios.sh should say {line}");
    }

    /// The plugin has the last word, so its list has to have everything. Except sentry mode, which no signal
    /// switches: see [`crate::bus`].
    #[test]
    fn the_plugin_knows_the_same_words() {
        let hpp = include_str!("../../../qtcar-bridge/car_table.hpp");
        for w in evpkg_spec::car::READS.iter().copied().chain(evuios_api::BODY_ACTIONS.iter().filter(|a| a.cap != evpkg_spec::Cap::BodySentry).map(|a| a.name)) {
            assert!(hpp.contains(&format!("\"{w}\"")), "{w}");
        }
    }
}
