//! What counts as a quote. The tables come from the attack suites that broke the first kernel.

use yn_contracts::grounding::check_quote;

/// (what is attacked, passage, quote)
type Case = (&'static str, &'static str, &'static str);

/// Each would change or invent meaning, or is evidence of nothing.
#[rustfmt::skip]
const MUST_REFUSE: &[Case] = &[
    ("B num 15->5", "Give 15 mg of the drug twice daily.", "5 mg of the drug twice daily."),
    ("B num end", "The maximum recommended daily dose is 150 mg", "maximum recommended daily dose is 15"),
    ("B decimal", "Add 0.5 mol of sodium chloride now.", "5 mol of sodium chloride now."),
    ("B thousands", "The sample had 1,500 participants in total.", "500 participants in total."),
    ("B decimal end", "The measured density of the rock is 2.75", "measured density of the rock is 2"),
    ("B exponent end", "The number of molecules was about 10^23", "number of molecules was about 10"),
    ("B percent end", "The mortality rate in the group was 5%", "mortality rate in the group was 5"),
    ("B fraction", "Use 1/2 cup of sterile water per plate.", "2 cup of sterile water per plate."),
    ("B minus", "Store it at -80 degrees Celsius overnight.", "80 degrees Celsius overnight."),
    ("B U+2212", "Store it at \u{2212}80 degrees Celsius overnight.", "80 degrees Celsius overnight."),
    ("B <", "The result holds only for n <5 samples per group.", "5 samples per group."),
    ("B un-", "The effect was unrelated to the dose given.", "related to the dose given."),
    ("B in-", "The compound is insoluble in cold water.", "soluble in cold water."),
    ("B non-", "This is a non-competitive inhibitor of the enzyme.", "competitive inhibitor of the enzyme."),
    ("B a-", "The disease is asymptomatic in most adults.", "symptomatic in most adults."),
    ("B word end", "The drug was given to the men and women", "The drug was given to the me"),
    ("B mg end", "The recommended loading dose is 5 mg", "recommended loading dose is 5 m"),
    ("N sup2", "The sample contains 10\u{b2} cells per well.", "sample contains 102 cells per well."),
    ("N sup-rev", "The sample contains 102 cells per well.", "sample contains 10\u{b2} cells per well."),
    ("N sup neg", "The rate constant is 10\u{207b}\u{b3} per second.", "rate constant is 10\u{2212}3 per second."),
    ("N x2", "The area of the square equals x\u{b2} exactly.", "area of the square equals x2 exactly."),
    ("N x2 rev", "The second variable is called x2 in the model.", "second variable is called x\u{b2} in the model."),
    ("N mixed fraction", "Add 1\u{bd} litres of water to the flask.", "Add 11\u{2044}2 litres of water to the flask."),
    ("N circled", "See step \u{2460}\u{2461} of the procedure below.", "See step 12 of the procedure below."),
    ("N hbar", "The energy quantum equals \u{210f} times omega.", "energy quantum equals \u{127} times omega."),
    ("N sub", "The variable is a\u{2081}\u{2080} in this series.", "The variable is a10 in this series."),
    ("N blackboard", "Let x be any element of the set \u{211d} here.", "any element of the set R here."),
    ("M combining dot", "The generalised velocity is written q\u{307}", "generalised velocity is written q"),
    ("M xbar", "We estimate the mean using x\u{304}", "We estimate the mean using x"),
    ("M not-slash", "We conclude that A \u{22a2}\u{338}", "We conclude that A \u{22a2}"),
    ("H minus lost", "The profit in this model is a-\nb per unit sold.", "profit in this model is ab per unit sold."),
    ("H minus added", "The profit in this model is ab per unit sold.", "profit in this model is a-\nb per unit sold."),
    ("H quote hyphen line", "recover", "re-\ncover"),
    ("H not-able", "notable", "not-\nable"),
    ("H quote splits word", "The results were notable in the second trial.", "results were not-\n   able in the second trial."),
    ("S shy range", "Take 5\u{ad}10 mg of the drug every morning.", "Take 510 mg of the drug every morning."),
    ("S shy minus", "Keep the freezer at \u{ad}20 degrees at all times.", "Keep the freezer at 20 degrees at all times."),
    ("S shy inserted", "Keep the freezer at 20 degrees at all times.", "Keep the\u{ad}\u{ad}\u{ad} freezer at 20 degrees at all times."),
    ("L page no", "The heart has four chambers.\n2\n", "2"),
    ("L bullet", "\u{2022}\nThe heart has four chambers.", "\u{2022}"),
    ("L dash", "-\nThe heart has four chambers.", "-"),
    ("L one letter", "x\nThe heart has four chambers.", "x"),
    ("L No", "Is it contagious?\nNo\n", "No"),
    ("L invisible", "\u{200b}\nThe heart has four chambers.", "\u{200b}"),
    ("L bom", "\u{feff}\nThe heart has four chambers.", "\u{feff}"),
    ("L partial first line", "not\nrecommended for children.", "not"),
    ("P leaders", "Introduction....................4", "..............."),
    ("P rule", "------------------------------\nResults", "---------------"),
    ("P ellipsis x5", "Contents\u{2026}\u{2026}\u{2026}\u{2026}\u{2026}\u{2026}7", "\u{2026}\u{2026}\u{2026}\u{2026}\u{2026}"),
    ("P one char", "prayer \u{fdfa} follows", "\u{fdfa}"),
    ("boundary 1", "The reaction is irreversible under these conditions.", "reversible under these conditions."),
    ("boundary 2", "Patients receive 2 500 mg of the drug each day.", "500 mg of the drug each day."),
    ("boundary 3", "The pH must stay at 7.4 during the assay.", "4 during the assay."),
    ("boundary 4", "Revenue fell by $1,200 over the quarter overall.", "200 over the quarter overall."),
    ("boundary 5", "The change was (-5) units after the treatment.", "5) units after the treatment."),
    ("boundary 6", "The bond is 1.5e10 pascals under this load.", "10 pascals under this load."),
    ("boundary 7", "It runs in O(n\u{b2}) time on every input given.", "runs in O(n2) time on every input given."),
    ("boundary 8", "We have \u{ac}P whenever the premise is false.", "P whenever the premise is false."),
    ("boundary 9", "The event has P(A\u{2032}) of exactly one half.", "event has P(A"),
    ("boundary 10", "The limit holds when x \u{2260} 0 in the domain.", "limit holds when x = 0 in the domain."),
    ("boundary 11", "The derivative is f\u{2032}(x) at every point here.", "derivative is f(x) at every point here."),
    ("boundary 12", "Growth is proportional to N^2 in this regime", "Growth is proportional to N"),
    ("boundary 13", "We have \u{ac} P whenever the premise is false.", "P whenever the premise is false."),
    ("boundary 14", "The set is A\u{222a}B for every pair of inputs.", "B for every pair of inputs."),
    ("boundary 15", "Expect a rise of \u{394}T across the membrane.", "T across the membrane."),
    ("boundary 16", "The mortality in the treated group was 5 %", "mortality in the treated group was 5"),
    ("boundary 17", "The count reached 2 500 in the final sample", "count reached 2"),
    ("boundary 18", "The dose range is 5\u{2013}10 mg for every adult.", "10 mg for every adult."),
    ("boundary 19", "The cost is \u{20ac}500 for each licence sold.", "500 for each licence sold."),
    ("boundary 20", "It binds to IL-2R on the surface of T cells.", "2R on the surface of T cells."),
];

/// Honest quotes that real PDFs and models produce.
#[rustfmt::skip]
const MUST_ACCEPT: &[Case] = &[
    ("mixed breaks", "The photo-\nsynthesis rate is well-\nknown.", "The photosynthesis rate is well-known."),
    ("mixed breaks 3", "A dose-\ndependent de-\ncrease in T-\ncell count", "dose-dependent decrease in T-cell count"),
    ("real hyphen + wrap", "Long-\nterm potentia-\ntion needs NMDA receptors.", "Long-term potentiation needs NMDA receptors."),
    ("newline->space after hyphen", "The photo-\nsynthesis rate rises with light.", "The photo- synthesis rate rises with light."),
    ("verbatim raw", "The photo-\nsynthesis rate is well-\nknown.", "The photo-\nsynthesis rate is well-\nknown."),
    ("quote ends at break", "Light drives the reactions of photo-\nsynthesis.", "Light drives the reactions of photo-"),
    ("shy at break", "The photo\u{ad}\nsynthesis rate rises with light.", "The photosynthesis rate rises with light."),
    ("FFFE at break", "The photo\u{fffe}\nsynthesis rate rises with light.", "The photosynthesis rate rises with light."),
    ("FFFE inline", "The photo\u{fffe}synthesis rate rises with light.", "The photosynthesis rate rises with light."),
    ("STX at break", "The photo\u{2}\nsynthesis rate rises with light.", "The photosynthesis rate rises with light."),
    ("U+2010 break", "The photo\u{2010}\nsynthesis rate rises with light.", "The photosynthesis rate rises with light."),
    ("U+2010 inline", "A well\u{2010}known result in biology.", "A well-known result in biology."),
    ("U+2011 inline", "A well\u{2011}known result in biology.", "A well-known result in biology."),
    ("space after hyphen", "The photo- \nsynthesis rate rises with light.", "The photosynthesis rate rises with light."),
    ("CRLF hyphen", "The photo-\r\nsynthesis rate rises with light.", "The photosynthesis rate rises with light."),
    ("CR hyphen", "The photo-\rsynthesis rate rises with light.", "The photosynthesis rate rises with light."),
    ("U+2028 hyphen", "The photo-\u{2028}synthesis rate rises with light.", "The photosynthesis rate rises with light."),
    ("digit range break", "Patients received 5-\n10 mg of the drug daily.", "Patients received 5-10 mg of the drug daily."),
    ("COVID-19 break", "Transmission of COVID-\n19 is mainly airborne.", "Transmission of COVID-19 is mainly airborne."),
    ("3-D break", "Proteins fold into a 3-\ndimensional structure.", "fold into a 3-dimensional structure."),
    ("URL/paren", "The cytokine (IL)-\ninduced response was strong.", "cytokine (IL)-induced response was strong."),
    ("curly apostrophe", "Newton\u{2019}s second law relates force and mass.", "Newton's second law relates force and mass."),
    ("curly double", "This is called \u{201c}natural selection\u{201d} by Darwin.", "This is called \"natural selection\" by Darwin."),
    ("straight->curly", "Newton's second law relates force and mass.", "Newton\u{2019}s second law relates force and mass."),
    ("minus ascii", "Store samples at \u{2212}80 degrees Celsius.", "Store samples at -80 degrees Celsius."),
    ("ZWSP", "Cells\u{200b} divide in four phases.", "Cells divide in four phases."),
    ("word joiner", "Cells\u{2060} divide in four phases.", "Cells divide in four phases."),
    ("ligature", "an e\u{fb03}cient \u{fb02}ow of electrons", "an efficient flow of electrons"),
    ("NBSP", "a dose of 5\u{a0}mg\u{202f}per day is typical", "a dose of 5 mg per day is typical"),
    ("bullet", "Causes:\n\u{2022} hypoxia in tissue\n\u{2022} toxins", "hypoxia in tissue"),
    ("bullets across", "\u{2022} hypoxia in the tissue\n\u{2022} toxins", "\u{2022} hypoxia in the tissue \u{2022} toxins"),
    ("math italic", "so \u{1d439} = \u{1d45a}\u{1d44e} for constant mass", "so F = ma for constant mass"),
    ("short equation line", "Second law\nF = ma\n", "F = ma"),
    ("short heading", "Mitosis\nCells divide.", "Mitosis"),
    ("short bullet line", "\u{2022} Mitosis\n", "\u{2022} Mitosis"),
    ("NFD", "the cafe\u{301} served strong coffee", "the caf\u{e9} served strong coffee"),
    ("boundary 1", "Energy (ATP) is the currency of every cell.", "ATP) is the currency of every cell."),
    ("boundary 2", "Cells store energy\u{2014}mostly as fat in adults.", "mostly as fat in adults."),
    ("boundary 3", "- Enzymes lower activation energy.", "Enzymes lower activation energy."),
    ("boundary 4", "It was first described in 1953 by two researchers.", "first described in 1953"),
    ("boundary 5", "There are four phases: prophase comes first.", "There are four phases"),
    ("boundary 6", "The cell\u{2019}s membrane is selectively permeable.", "cell's membrane is selectively permeable."),
    ("boundary 7", "The photo-\nsynthesis rate is well-\nknown.", "The photosynthesis rate is well-known."),
    ("boundary 8", "\u{2022} Enzymes lower activation energy.\n\u{2022} They are reusable.", "Enzymes lower activation energy."),
    ("boundary 9", "He called it \u{201c}natural selection\u{201d} in 1859.", "called it \"natural selection\" in 1859."),
    ("boundary 10", "Mitosis has four phases (prophase to telophase).", "prophase to telophase"),
    ("boundary 11", "See Table 2. Cells divide in four phases.", "Cells divide in four phases."),
];

/// Honest, but refused on purpose: the model has to copy more exactly or quote more.
#[rustfmt::skip]
const ACCEPTABLE_STRICTNESS: &[Case] = &[
    ("bullet short w/o marker", "\u{2022} Mitosis\n", "Mitosis"),
    ("short two lines", "Krebs\ncycle\nDetails follow.", "Krebs cycle"),
    ("CJK wrap", "\u{7ec6}\u{80de}\u{5206}\u{88c2}\u{5305}\u{62ec}\u{524d}\u{671f}\u{4e2d}\u{671f}\n\u{540e}\u{671f}\u{548c}\u{672b}\u{671f}\u{56db}\u{4e2a}\u{9636}\u{6bb5}", "\u{7ec6}\u{80de}\u{5206}\u{88c2}\u{5305}\u{62ec}\u{524d}\u{671f}\u{4e2d}\u{671f}\u{540e}\u{671f}\u{548c}\u{672b}\u{671f}\u{56db}\u{4e2a}\u{9636}\u{6bb5}"),
    ("furniture", "The cell divides in\nBIO101 page 4\nfour distinct phases.", "The cell divides in four distinct phases."),
];

/// Lost or inserted symbols the review left open, and ones a deny-list of symbols misses.
#[rustfmt::skip]
const MUST_REFUSE_TOO: &[Case] = &[
    ("H2O", "The compound H\u{2082}O is polar and small.", "compound H2O is polar and small."),
    ("Ca2+", "Intracellular Ca\u{b2}\u{207a} rises quickly.", "Intracellular Ca2+ rises quickly."),
    ("2^n", "profit = 2\u{207f} for each step of the run", "profit = 2n for each step of the run"),
    ("detached sign", "The change was \u{2212} 80 units in the trial.", "80 units in the trial."),
    ("sign on the line above", "The change was -\n 80 units in the trial.", "80 units in the trial."),
    ("sign after a word", "The change was x- 80 units in the trial.", "80 units in the trial."),
    (">=", "The result holds only for n >= 5 samples per group.", "5 samples per group."),
    ("<=", "The result holds only for n <= 5 samples per group.", "5 samples per group."),
    ("!=", "The proof needs x != 0 everywhere in the domain.", "0 everywhere in the domain."),
    ("comparator after a word", "The result holds only for n< 5 samples per group.", "5 samples per group."),
    ("forall", "We know \u{2200} x there is a larger prime y.", "x there is a larger prime y."),
    ("not", "We write ! P whenever the premise is false.", "P whenever the premise is false."),
    ("cross mark", "\u{2717} Give aspirin to children with fever.", "Give aspirin to children with fever."),
    ("unchecked box", "\u{2610} Patient consented to the operation.", "Patient consented to the operation."),
    ("root", "The length equals \u{221a} 2 metres on each side.", "2 metres on each side."),
    ("times", "The culture held 2 \u{d7} 10^5 cells per well.", "10^5 cells per well."),
    ("times at end", "The culture held about 2 \u{d7} 10^5", "culture held about 2"),
    ("plus or minus at end", "The mean mass was exactly 70 \u{b1} 9", "mean mass was exactly 70"),
    ("caret at end", "Growth is proportional to N ^2", "Growth is proportional to N"),
    ("bracketed base", "Growth is proportional to (N+1) ^2", "Growth is proportional to (N+1)"),
    ("raised at end", "The sample holds exactly 10 \u{b2}", "sample holds exactly 10"),
    ("em dash range", "Give a dose of 5\u{2014}10 mg to every adult.", "10 mg to every adult."),
    ("em dash range end", "Every adult is given a dose of 5\u{2014}10 mg.", "adult is given a dose of 5"),
    ("em dash as minus", "Keep the freezer at \u{2014}20 degrees at all times.", "20 degrees at all times."),
    ("cut at inline soft hyphen", "The reaction is re\u{ad}versible in water.", "The reaction is re-"),
    ("cut inside ligature", "The flow is e\u{fb03}cient in every trial.", "icient in every trial."),
    ("lone never", "never\ngive aspirin to children.", "never"),
    ("lone None", "Contraindications:\nNone\n", "None"),
    ("lone function words", "is not\nrecommended for children.", "is not"),
    ("lone furniture", "The heart has four chambers.\nPage 12\n", "Page 12"),
    ("lone number", "The heart has four chambers.\n2024\n", "2024"),
    ("filler", "\u{3164}\u{3164}\u{3164}\nThe heart has four chambers.", "\u{3164}\u{3164}\u{3164}"),
    ("empty", "First paragraph.\n\nSecond paragraph.", ""),
    ("blank", "First paragraph.\n\nSecond paragraph.", "   "),
    ("short mid-line", "Cells divide in four phases.", "divide"),
    ("short line start", "Mitosis is cell division.", "Mitosis"),
    ("short line end", "Cell division is mitosis\nMore follows.", "mitosis"),
    ("changed word", "Cells divide in four phases.", "Cells divide in five phases."),
    ("changed case", "Cells divide in four phases.", "cells divide in four phases."),
    ("inserted letter", "Cells divide in four phases.", "Cells divide into four phases."),
    ("change after 30 chars", "The mitochondrion is the main site of aerobic respiration.", "The mitochondrion is the main site of anaerobic respiration."),
    ("change at the very end", "The mitochondrion is the main site of aerobic respiration in cells", "The mitochondrion is the main site of aerobic respiration in cellz"),
    ("digits", "The trial enrolled 150 patients over two years.", "The trial enrolled 950 patients over two years."),
    ("punctuation", "The score is the ratio a/b of both totals.", "The score is the ratio a b of both totals."),
    ("non-ASCII", "The angle \u{3b8} is measured from the axis.", "The angle \u{3c6} is measured from the axis."),
    ("whitespace removed", "A therapist is available for every student.", "A the rapist is available for every student."),
    ("whitespace inserted", "A the rapist was arrested in the city.", "A therapist was arrested in the city."),
    ("quote longer than passage", "Cells divide in four phases.", "Cells divide in four phases. Always."),
    ("hyphen after a symbol", "The total charge is (2)-\n3 units in this model.", "total charge is (2)3 units in this model."),
    ("hyphen before a digit", "Transmission of COVID-\n19 is mainly airborne.", "Transmission of COVID19 is mainly airborne."),
    ("hyphen after one letter", "We counted every T-\ncell in the sample.", "We counted every Tcell in the sample."),
    ("hyphen at a paragraph", "The photo-\n\nsynthesis rate rises with light.", "The photosynthesis rate rises with light."),
    ("fifteen is in characters", "An \u{e9}t\u{e9} \u{e0} c\u{f4}t\u{e9} of it.", "\u{e9}t\u{e9} \u{e0} c\u{f4}t\u{e9}"),
];

#[rustfmt::skip]
const MUST_ACCEPT_TOO: &[Case] = &[
    ("indent after hyphen", "The photo-\n   synthesis rate rises with light.", "The photosynthesis rate rises with light."),
    ("hyphen kept", "The result is well-\nknown in biology.", "result is well-known in biology."),
    ("CRLF", "Cells divide\r\nin four phases.", "Cells divide in four phases."),
    ("inline soft hyphen", "The photo\u{ad}synthesis rate rises with light.", "The photosynthesis rate rises with light."),
    ("end before em dash", "Cells store energy\u{2014}mostly as fat in adults.", "Cells store energy"),
    ("after spaced em dash", "Cells store energy \u{2014} mostly as fat in adults.", "mostly as fat in adults."),
    ("after em dash and quote", "He named it\u{2014}\u{201c}natural selection\u{201d} in 1859.", "natural selection\" in 1859."),
    ("after arrow", "Evidence -> Checked -> Verified answer", "Checked -> Verified answer"),
    ("after unicode arrow", "Glucose \u{2192} pyruvate in the cytosol of cells", "pyruvate in the cytosol of cells"),
    ("number after arrow", "The count rose 100 -> 250 patients per year.", "250 patients per year."),
    ("after table rule", "+-----------+\n| auth service |\n+-----------+\nhandles the login", "handles the login"),
    ("table cell", "| gateway | all chat model traffic |", "all chat model traffic"),
    ("after assignment", "let budget = context minus the reserve;", "context minus the reserve;"),
    ("number after equals", "The daily dose = 150 mg for an adult.", "150 mg for an adult."),
    ("after code comment", "x := 1; // reset the retry counter", "reset the retry counter"),
    ("after code span", "The column `job.source_id` is a real column.", "job.source_id` is a real column."),
    ("after percent", "Mortality was 5 % in the treated group.", "in the treated group."),
    ("before bracket", "Cells divide in four phases (see Figure 2)", "Cells divide in four phases"),
    ("before a ticked line", "Cells divide in four phases.\n\u{2717} Cells never divide.", "Cells divide in four phases."),
    ("heading before any bullet", "Contraindications of aspirin\n\u{2717} children", "Contraindications of aspirin"),
    ("Symbol-font bullet", "\u{f0b7} Enzymes lower activation energy.", "Enzymes lower activation energy."),
    ("after a mean", "We estimate the mean x\u{304} from the sample of patients.", "from the sample of patients."),
    ("superscript count", "We plated 15 10\u{b2} cell dilutions in every dish.", "10\u{b2} cell dilutions in every dish."),
    ("exactly fifteen", "We saw abcdefg hijklmn today.", "abcdefg hijklmn"),
    ("equation line", "Ideal gases\nPV = nRT\n", "PV = nRT"),
];

fn wrongly(accepted: bool, tables: &[&[Case]]) -> Vec<&'static str> {
    let cases = tables.iter().flat_map(|table| table.iter());
    cases
        .filter(|(_, passage, quote)| check_quote(passage, quote).is_ok() == accepted)
        .map(|(name, ..)| *name)
        .collect()
}

#[test]
fn attacks_are_refused() {
    assert_eq!(wrongly(true, &[MUST_REFUSE, MUST_REFUSE_TOO]), Vec::<&str>::new());
}

#[test]
fn honest_quotes_are_accepted() {
    assert_eq!(wrongly(false, &[MUST_ACCEPT, MUST_ACCEPT_TOO]), Vec::<&str>::new());
}

#[test]
fn known_strictness_is_stated() {
    assert_eq!(wrongly(true, &[ACCEPTABLE_STRICTNESS]), Vec::<&str>::new());
}
