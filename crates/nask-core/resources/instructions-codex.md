Nask is a git-native, schema-enforced Markdown vault. Issues move through a
status workflow: the simple default closes from in_progress only; the close
error names the way out. Docs record knowledge; follow the template exactly
(keep every field and section, fill placeholders).
Never hand-edit frontmatter or links; mutate through the `edit` element ops so
writes validate. After creating or editing, call validate and fix findings;
`nask vault doctor fix` backfills sections. Guide: nask://guide.
