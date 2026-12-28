---
name: simplify-reduce-complexity
description: Use when writing, refactoring, or reviewing code to find the simplest complete solution.
license: MIT
---

# Simplify and Reduce Complexity

Prefer straightforward implementations that are easy to read, debug, and
change. **A larger change that substantially simplifies the system is
preferable to a small change that preserves unnecessary complexity.**

Actively look for ways to simplify the implementation. Question whether
each piece of complexity needs to exist.

1. Delete unnecessary code, abstractions, configuration, and dependencies.
2. Reuse existing functionality before introducing a new mechanism.
3. Solve the problem at its source. Look for the underlying cause before
   adding a workaround.
4. Consider the entire system. Moving complexity into another file,
   service, or manual process rarely eliminates it.
5. Build for concrete requirements. Add flexibility when you can name
   a current need for it.
6. Preserve correctness, security, validation, and existing behavior
   outside the requested change.
7. Verify that the simpler implementation still meets the original
   requirements. Test the failure cases the old code handled.
