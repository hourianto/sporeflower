//! Inspect only allocation boundaries requiring program-wide source planning.
use sporeflower::{
    api::{ApiCatalog, ApiOptions},
    input::Input,
    program::Program,
};
use std::path::Path;

fn main() -> anyhow::Result<()> {
    let catalog = ApiCatalog::bundled()?;
    for path in std::env::args().skip(1) {
        let input = Input::read(Path::new(&path))?;
        let selected = catalog.select(input.classes(), &ApiOptions::default())?;
        let program = Program::from_input(&input, &selected)?;
        let plan = program.initialization_plan();
        println!("{path}: {:?}", plan.statistics);
    }
    Ok(())
}
