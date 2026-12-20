use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;
use yournotes::services::parser::{Flags, Parser, read_pdf, router};
use yournotes::{config, web};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [mode, pages, text, min, unreadable, image] = &args[..]
        && mode == "child"
    {
        let mut file = Vec::new();
        std::io::stdin().read_to_end(&mut file)?;
        let result = read_pdf(
            &file,
            pages.parse()?,
            text.parse()?,
            Flags { min_chars: min.parse()?, unreadable_percent: unreadable.parse()?, image_percent: image.parse()? },
        );
        std::io::stdout().write_all(&serde_json::to_vec(&result)?)?;
        return Ok(());
    }
    yournotes::log::init("parser");
    let limits = config::Limits::load();
    let max_file = limits.max_file_bytes() as usize;
    let state = Arc::new(Parser {
        timeout: Duration::from_secs(limits.parse_seconds),
        memory_mb: limits.parse_memory_mb,
        max_pages: limits.max_pages,
        max_text_bytes: limits.max_text_mb * 1024 * 1024,
        flags: Flags {
            min_chars: limits.flag_min_chars,
            unreadable_percent: limits.flag_unreadable_percent,
            image_percent: limits.flag_image_percent,
        },
        max_file_bytes: limits.max_file_bytes() as usize,
        slot: tokio::sync::Semaphore::new(1),
    });
    let runtime = tokio::runtime::Runtime::new()?;
    runtime
        .block_on(web::serve(&config::env_or("LISTEN", "0.0.0.0:8080"), web::service(router(state), None, max_file)))?;
    Ok(())
}
