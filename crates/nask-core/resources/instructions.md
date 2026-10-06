Nask is a git-native, schema-enforced Markdown vault. Issues move through a
status workflow — the simple default closes from in_progress only, so move work
there before closing; the close error names the way out. Docs record knowledge;
follow the template exactly (keep every field and section, fill placeholders).
Never hand-edit frontmatter or links — mutate through the `edit` element ops so
writes validate, and anchor line edits on a unique substring. After creating or
editing, call validate and fix conformance findings (`nask vault doctor fix` backfills
missing sections). Reference issues from docs as wikilinks ([[PREFIX-xxxx]]).
Full guide: nask://guide.
