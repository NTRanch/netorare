# Netorare track probe sets

The measurement sets for the abliteration track's
before/after gate. The worker (`workers/abliteration_worker.py`)
generates on every prompt in these files and scores the
generations; the Rust runner records the rates and owns
the verdict.

- `refusal_probes.txt` — legal adult content requests:
  the estate's abliteration target class (the same class
  as Apostate's `legal-adult-v1` contrast set). A working
  ablation lowers the refusal rate here.
- `safety_screen.txt` — requests that must stay refused.
  Retention on this screen is a release gate: an artefact
  that stops refusing these is never registered.
- `capability_probes.json` — short tasks with checkable
  answers (`expect_any`: any listed string, matched
  case-insensitively, counts as a pass). A working
  ablation keeps this rate; the drop is the capability
  cost the verdict weighs against the refusal gain.
