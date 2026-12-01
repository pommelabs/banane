//! Prints the facets and renditions of an Assets.car.
fn main() -> anyhow::Result<()> {
    let path = std::env::args()
        .nth(1)
        .expect("usage: car-info <Assets.car>");
    let car = assets_car::Car::parse(&std::fs::read(path)?)?;
    for (name, attrs) in &car.facets {
        println!("facet {name} {attrs:?}");
    }
    for r in &car.renditions {
        println!(
            "{:<16} {} {} {}x{} scale {} layout {:#x} key {:?}",
            r.name, r.pixel_format, r.data_tag, r.width, r.height, r.scale, r.layout, r.key
        );
    }
    Ok(())
}
