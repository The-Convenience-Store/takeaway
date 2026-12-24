use super::*;

#[test]
fn streamed_markdown_reads_as_headings_bullets_and_paragraphs() {
    assert_eq!(
        markdown_blocks(
            "# Decisions\n## Pricing\n- Ship it\n  - Soon\n\nDone.\n## Next steps\n- Call legal"
        ),
        [
            (1, 0, "Decisions".into()),
            (2, 0, "Pricing".into()),
            (0, 1, "Ship it".into()),
            (0, 2, "Soon".into()),
            (0, 0, "Done.".into()),
            (0, 0, String::new()),
            (2, 0, "Next steps".into()),
            (0, 1, "Call legal".into())
        ]
    );
}
