# RFC 0010 — Help with pitu.toml in the editor

**Draft**, 28 December 2026 · [#225](https://github.com/sokmo-io/pitu/issues/225)

## Problem

A spelling mistake in a setting shows up only when Pitu reads the file. An editor can suggest keys and mark a quoted port if it has a JSON Schema for the installed release.

## Decision

Keep TOML and the checks of Pitu unchanged. Give each release its own file at
`https://pitu.sokmo.io/schema/<version>/pitu.json`. The first comment of a configuration can name it. When the editor is offline it can use a local copy. Pitu never fetches it.

Generate the file in the tests of `pitu-config`. The reader knows the keys and choices. The declarations have the types and descriptions. This keeps the work out of the server. It ties the generator to the way we write the declarations, so a field it cannot read must fail the test.

## Limits and checks

The editor can check the shape of each table. Only Pitu checks that sites agree with one another, for example that two sites never claim the same name.

Check the release file against the types, try a quoted port and an unknown key, and check the examples of the guides against the schema and with `pitu --check`. At release time, publish the new file alongside the older ones and open the example in an editor with schema support.
