# Example handler registry

Usable as a local source for `POST /api/v1/handler-repos`
(`{"source": "<path to this directory>"}` — it must be a git repo;
`git init && git add -A && git commit` first if you copy it).

Handlers: `com.example.text.word_count` (python),
`com.example.text.slugify` (typescript),
`com.example.text.line_count` (bash). Same content seeds the
local registry at `$RAXOR_LAKE_DIR/handlers-repo` on first start.
