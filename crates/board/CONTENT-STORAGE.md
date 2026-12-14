# Ordinary card content storage

`Board::create_card_with_content` writes revision 1 and optional ordinary
content together. `Board::card_with_content` returns the `Card` and its
`CardContent` from the same SQLite snapshot. `Board::edit_card_content` takes
an expected card revision and records one attributed revision atomically with
the patch, including for a no-op. Use the revision from the paired read for
read/modify/write. `Board::cards_with_content` returns the board's ordinary
cards and content from one statement snapshot. `Board::edit_card_with_content`
accepts a `PartialEdit` and content patch, resolving omitted fields inside one
revision-checked transaction and recording a single attributed revision. Older
claims are fenced just as for other card edits.

Each field has its own `ContentUpdate`: `Keep` (default) preserves it; `Set`
replaces it exactly; `Clear` restores the empty value. On creation `Keep` and
`Clear` both mean empty. Description whitespace and newlines are preserved;
checks are an ordered list, including duplicates and empty strings. There is
no content history. These APIs do not expose or change reviewed feature briefs
or plan products. A card that carries feature metadata may have separate
ordinary content; editing it does not edit that metadata. Project roots do not
accept content edits.

## Compatibility and rollback

The table `runtime_board_card_content` is board-owned, despite its prefix. The
pre-content schema guard at `df25661` rejects an arbitrary additional table,
but deliberately excludes `runtime_*` tables. The new guard validates this
one reserved table while retaining the old base-schema check. Opening a known
legacy database adds the table in a transaction without backfilling rows or
changing card revisions; version 0 is adopted as version 1 as before. Version
1 stays at version 1. Unknown schemas and conflicting definitions are rejected.

For a rollback to the pre-content release, stop the upgraded server before
starting the old one against the same database. No schema downgrade, table
drop, or backup restore is needed for compatibility with `df25661`. That
release ignores the side table; ordinary content remains in the database and
is accessible when reopened by the newer release. Regular card revisions and
history remain readable by either release. This is storage compatibility, not
an authorization to deploy or roll back a live server.
