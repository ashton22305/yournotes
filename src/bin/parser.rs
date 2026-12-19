use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;
use yournotes::services::parser::{Parser, read_pdf, router};
use yournotes::{config, web};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [mode, pages, text] = &args[..]
        && mode == "child"
    {
        let mut file = Vec::new();
        std::io::stdin().read_to_end(&mut file)?;
        let result = read_pdf(&file, pages.parse()?, text.parse()?);
        std::io::stdout().write_all(&serde_json::to_vec(&result)?)?;
        return Ok(());
    }
    yournotes::log::init("parser");
    let limits = config::Limits::load();
    let state = Arc::new(Parser {
        timeout: Duration::from_secs(limits.parse_seconds),
        memory_mb: limits.parse_memory_mb,
        max_pages: limits.max_pages,
        max_text_bytes: limits.max_text_mb * 1024 * 1024,
        max_file_bytes: limits.max_file_bytes() as usize,
        slot: tokio::sync::Semaphore::new(1),
    });
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(web::serve(&config::env_or("LISTEN", "0.0.0.0:8080"), web::service(router(state), None)))?;
    Ok(())
}
