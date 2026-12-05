---
type: switch
title: Check Validation Command
config:
  cases:
    '""': discover
  on: context.request.validation_command
  otherwise: validate
routes:
  discover:
    to: discover_validation
  validate:
    to: validate
---
