use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;
use yournotes::config::{Limits, env_or};
use yournotes::services::parser::{Flags, Parser, read_pdf, router};
use yournotes::web;

type Failure = Box<dyn std::error::Error>;

/// Reads one PDF from standard input and writes what it holds as JSON. Run by the service itself,
/// under memory and time limits, so a bad file cannot take the service down.
fn read_one(args: &[String]) -> Result<(), Failure> {
    let [pages, text, min, unreadable, image] = args else {
        return Err("the child needs five numbers".into());
    };
    let mut file = Vec::new();
    std::io::stdin().read_to_end(&mut file)?;
    let flags =
        Flags { min_chars: min.parse()?, unreadable_percent: unreadable.parse()?, image_percent: image.parse()? };
    let result = read_pdf(&file, pages.parse()?, text.parse()?, flags);
    std::io::stdout().write_all(&serde_json::to_vec(&result)?)?;
    Ok(())
}

fn state(limits: &Limits) -> Arc<Parser> {
    let flags = Flags {
        min_chars: limits.flag_min_chars,
        unreadable_percent: limits.flag_unreadable_percent,
        image_percent: limits.flag_image_percent,
    };
    Arc::new(Parser {
        timeout: Duration::from_secs(limits.parse_seconds),
        memory_mb: limits.parse_memory_mb,
        max_pages: limits.max_pages,
        max_text_bytes: limits.max_text_mb * 1024 * 1024,
        flags,
        max_file_bytes: limits.max_file_bytes() as usize,
        slot: tokio::sync::Semaphore::new(1),
    })
}

fn main() -> Result<(), Failure> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(("child", rest)) = args.split_first().map(|(mode, rest)| (mode.as_str(), rest)) {
        return read_one(rest);
    }
    yournotes::log::init("parser");
    let limits = Limits::load()?;
    let app = web::service(router(state(&limits)), None, limits.max_file_bytes() as usize, &limits);
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(web::serve(&env_or("LISTEN", "0.0.0.0:8080")?, app))?;
    Ok(())
}
