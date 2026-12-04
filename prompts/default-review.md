# Review instructions (org default — no per-repo REVIEW.md configured)

No `REVIEW.md` is committed for this repo, so assume the org default operating point.

## Product context

- **Stage:** pre-PMF, early. Shipping and iteration speed matter more than hardening for scale.
- **Userbase:** fewer than 10 users, often a single operator. Abstractions, flags, parallel modes, and defensive edge-case handling sized for thousands of users are over-engineering at this stage, not robustness.
- **Spec rigidity:** treat specs and inferred intent as sketches, not contracts. A handled edge case the intent never asked for is a cost, not a feature.
- **Optimize for developer time:** elegant, DRY code that is easy to build on; every maintained code path taxes iteration speed.

If this repo needs a different operating point, commit `REVIEW.md` to the base branch.
