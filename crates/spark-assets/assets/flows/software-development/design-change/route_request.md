---
type: switch
title: Route Request
config:
  cases:
    '""': new
  on: context.request.artifact_path
  otherwise: existing
routes:
  existing:
    to: draft
  new:
    to: prepare_drafts
---
