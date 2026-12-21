use std::io::{Read, Write};
use std::sync::Arc;
use std::time::Duration;
use yournotes::config::{Limits, env_or};
use yournotes::services::office::OfficeLimits;
use yournotes::services::parser::{Flags, Parser, Rules, read, router};
use yournotes::services::render::{PictureRules, draw};
use yournotes::web;

type Failure = Box<dyn std::error::Error>;

/// Reads one file from standard input and writes what it holds as JSON. Run by the service itself,
/// under memory and time limits, so a bad file cannot take the service down.
fn read_one(args: &[String]) -> Result<(), Failure> {
    let [media_type, rules] = args else {
        return Err("the child needs a type and its rules".into());
    };
    let mut file = Vec::new();
    std::io::stdin().read_to_end(&mut file)?;
    let result = read(media_type, &file, &serde_json::from_str::<Rules>(rules)?);
    std::io::stdout().write_all(&serde_json::to_vec(&result)?)?;
    Ok(())
}

/// Draws the pages named from the PDF on standard input, a line for each.
fn draw_some(args: &[String]) -> Result<(), Failure> {
    let [rules, pages] = args else {
        return Err("drawing needs its rules and pages".into());
    };
    let mut file = Vec::new();
    std::io::stdin().read_to_end(&mut file)?;
    let pages: Vec<u32> = serde_json::from_str(pages)?;
    Ok(draw(&file, &pages, &serde_json::from_str(rules)?, &mut std::io::stdout())?)
}

fn pictures(limits: &Limits) -> PictureRules {
    PictureRules {
        image_percent: limits.picture_image_percent,
        min_shapes: limits.picture_min_shapes,
        side_px: limits.picture_side_px,
        jpeg_quality: limits.picture_jpeg_quality,
        max_per_file: limits.max_pictures_per_file,
        max_image_side_px: limits.max_image_side_px,
        max_total_bytes: limits.picture_total_mb * 1024 * 1024,
    }
}

fn rules(limits: &Limits) -> Rules {
    let flags = Flags {
        min_chars: limits.flag_min_chars,
        unreadable_percent: limits.flag_unreadable_percent,
        image_percent: limits.flag_image_percent,
    };
    let office = OfficeLimits {
        max_entries: limits.office_max_entries,
        max_unpacked_bytes: limits.office_max_unpacked_mb * 1024 * 1024,
        max_ratio: limits.office_max_ratio,
    };
    Rules {
        max_pages: limits.max_pages,
        max_text_bytes: limits.max_text_mb * 1024 * 1024,
        text_unit_lines: limits.text_unit_lines,
        flags,
        office,
        max_heading_chars: limits.max_heading_chars,
        max_tag_bytes: limits.max_tag_bytes(),
        pictures: pictures(limits),
    }
}

fn state(limits: &Limits) -> Arc<Parser> {
    Arc::new(Parser {
        timeout: Duration::from_secs(limits.parse_seconds),
        draw_timeout: Duration::from_secs(limits.render_seconds),
        memory_mb: limits.parse_memory_mb,
        rules: rules(limits),
        max_file_bytes: limits.max_file_bytes() as usize,
        slot: tokio::sync::Semaphore::new(1),
    })
}

fn main() -> Result<(), Failure> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.split_first().map(|(mode, rest)| (mode.as_str(), rest)) {
        Some(("child", rest)) => return read_one(rest),
        Some(("draw", rest)) => return draw_some(rest),
        _ => {}
    }
    yournotes::log::init("parser");
    let limits = Limits::load()?;
    let app = web::service(router(state(&limits)), None, limits.max_file_bytes() as usize, &limits);
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(web::serve(&env_or("LISTEN", "0.0.0.0:8080")?, app))?;
    Ok(())
}
