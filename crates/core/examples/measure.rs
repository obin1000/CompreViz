//! Measures how long a file takes to analyse and to look around in:
//! `cargo run --release -p compreviz-core --example measure -- FILE`

use std::time::{Duration, Instant};

use compreviz_core::{Control, Document, ElementRef};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("usage: measure FILE")?;
    let data = std::fs::read(&path)?;
    let size = data.len();

    let start = Instant::now();
    let doc = Document::parse(data.into(), None, &path, &Control::default())?;
    let elements: u64 = doc.segments().iter().map(|s| s.element_count).sum();
    println!("{}: {size} bytes → {} bytes", doc.format().name(), doc.output_len());
    println!("analysis: {:.2?}", start.elapsed());
    println!("{} parts, {elements} elements", doc.nodes().len());
    for problem in doc.diagnostics().iter().take(5) {
        println!("{:?}: {}", problem.severity, problem.message);
    }

    // Look at places spread over the file, as someone jumping around would.
    let mut longest = 0;
    let mut slowest = [Duration::ZERO; 3];
    for i in 0..200u64 {
        let bit = doc.total_bits() / 200 * i;
        let start = Instant::now();
        let Some(at) = doc.element_at_bit(bit) else { continue };
        slowest[0] = slowest[0].max(start.elapsed());

        let count = doc.segment(at.segment).element_count;
        let mut copies = (at.index..count).map(|index| ElementRef { index, ..at });
        let Some(copy) = copies.find(|&at| !doc.sources(at).is_empty()) else { continue };
        let element = doc.element(copy);
        let output = element.output_start..element.output_end();
        let start = Instant::now();
        let preview = doc.preview(output.clone(), &|| true);
        assert!(preview.iter().all(Option::is_some));
        slowest[1] = slowest[1].max(start.elapsed());

        // Tracing to the very start of a long chain is the worst case.
        if i % 20 == 19 {
            let start = Instant::now();
            let origins = doc.origins(output, &|| true);
            slowest[2] = slowest[2].max(start.elapsed());
            longest = longest.max(origins.longest_chain);
        }
    }
    let start = Instant::now();
    let analysis = doc.analyse(None, &|| true).expect("not stopped");
    println!("statistics: {:.2?}", start.elapsed());
    println!(
        "ideal size: {:.0} bytes (order 0), {:.0} bytes (order 1)",
        analysis.order_0_bits() / 8.0,
        analysis.order_1_bits() / 8.0
    );
    let start = Instant::now();
    let phrases = doc.phrases(None, 500, &|| true).expect("not stopped");
    println!("phrases: {:.2?}", start.elapsed());
    println!(
        "{} copies of {} phrases{}",
        phrases.copies,
        phrases.distinct,
        if phrases.is_approximate { " (approximately)" } else { "" }
    );
    println!("slowest of 200 jumps: {:.2?}", slowest[0]);
    println!("slowest preview: {:.2?}", slowest[1]);
    println!("slowest trace to literals: {:.2?}, longest chain {longest}", slowest[2]);
    Ok(())
}
