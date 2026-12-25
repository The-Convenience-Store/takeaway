mod enhance;
mod guesses;
mod title;
mod transcript_patch;
mod typed;

use takeaway_template_eval::EvalCase;
use takeaway_template_eval::Failed;

pub fn all(samples: usize) -> Result<Vec<EvalCase>, Failed> {
    let mut cases = vec![
        title::empty_note(samples)?,
        transcript_patch::fix_typo(samples)?,
        transcript_patch::no_change(samples)?,
        enhance::structured_summary(samples)?,
    ];
    cases.extend(guesses::all(samples)?);
    cases.extend(typed::all(samples)?);
    Ok(cases)
}
