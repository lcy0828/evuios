fn main() -> std::io::Result<()> {
    evuios_vehicle::table::builtin().check().map_err(std::io::Error::other)?;
    std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/../../qtcar-bridge/car_table.gen.hpp"), evuios_vehicle::table::header())
}
