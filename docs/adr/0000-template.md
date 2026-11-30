# ADR NNNN: <Short decision title>

## Context

Describe the forces at play: the requirement, the constraints (platform,
budget, security, spec sections), and what fails today. Cite spec section
numbers and relevant issues. State the decision deadline or phase if any.

## Decision

State the decision in one or two active sentences ("We will ..."), then the
mechanics: what is adopted, where it lives, and how it interacts with the rest
of the system. Make it falsifiable — a reviewer should be able to tell whether
code violates this ADR.

## Alternatives considered

For each serious alternative: what it is, why it was plausible, and the concrete
reason it lost. Include "do nothing / keep current state" when relevant. An
alternative rejected only because "we prefer the other" is not a reason.

## Consequences

What gets easier, what gets harder, and what new obligations appear (CI gates,
docs, migrations, follow-up crates). Include positive, negative, and neutral
outcomes, and note anything a future reader would otherwise mistake for an
accident.

## Status

`Proposed` | `Accepted` | `Superseded` | `Deprecated`. For supersession, link
the replacing ADR. For deprecation, state the exit criteria.

## Date

`YYYY-MM-DD` (ISO 8601, local team date). For amendments, keep the original
date and add "Amended: YYYY-MM-DD".

---

_Template based on Michael Nygard, "Documenting Architecture Decisions"
(2011). Keep sections in this order; delete none._
