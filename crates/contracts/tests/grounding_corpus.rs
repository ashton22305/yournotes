//! Honest quotes from real prose, tables and code: every word-aligned run of this repository's
//! own design documents, as a model copying exactly would quote it.

use yn_contracts::grounding::check_quote;

#[test]
fn honest_corpus_is_accepted() {
    let text = concat!(
        include_str!("../../../docs/DESIGN.md"),
        "\n\n",
        include_str!("../../../docs/contracts.md")
    );
    let (mut tried, mut refused) = (0usize, vec![]);
    for para in text.split("\n\n").filter(|p| p.len() > 20) {
        let words: Vec<(usize, usize)> = para
            .split_whitespace()
            .map(|w| {
                let start = w.as_ptr() as usize - para.as_ptr() as usize;
                (start, start + w.len())
            })
            .collect();
        for a in 0..words.len() {
            for b in a..words.len().min(a + 10) {
                let quote = &para[words[a].0..words[b].1];
                let squashed = quote.split_whitespace().collect::<Vec<_>>().join(" ");
                if quote.chars().filter(|c| c.is_alphanumeric()).count() < 10 || squashed.chars().count() < 16 {
                    continue;
                }
                tried += 1;
                if check_quote(para, quote).is_err() {
                    refused.push(quote.to_owned());
                }
            }
        }
    }
    assert!(tried > 20_000, "the corpus shrank to {tried}");
    // DESIGN 17 allows 10% wrongly refused overall; the code check alone must stay far below that.
    assert!(
        refused.len() * 200 < tried,
        "{} of {tried} refused, e.g. {:?}",
        refused.len(),
        &refused[..refused.len().min(10)]
    );
}
