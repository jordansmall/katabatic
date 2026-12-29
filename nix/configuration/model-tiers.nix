# spindrift exports no model-tier list in Nix (its own lives in Go and
# env-schema doc strings), so Katabatic keeps the names itself. The check
# `model-tier-keys-match-spindrift` fails the build if this drifts from the
# pinned env-schema.
[
  "MODEL"
  "REVIEW_MODEL"
  "WORKER_MODEL"
  "SCOUT_MODEL"
  "FILER_MODEL"
]
