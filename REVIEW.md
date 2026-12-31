# Review instructions

These instructions are for any reviewer of a change here: Greptile, CodeRabbit, Claude, heelr's reviewers, or a person. [AGENTS.md](AGENTS.md) holds the rules, and this file says which breaks matter most.

## Important

Reserve Important for these. Everything else is a Nit at most.

- **A bug.** Give the input or state that fails, and what happens.
- **A risk to hardware.** A test or default that could reach real lights, a driver that probes for devices or accepts a model it doesn't name, a rescan by OpenRGB other than the one that [AGENTS.md](AGENTS.md#hardware) allows after a sleep, a write to a device's saved memory or firmware, or a command outside the driver's list.
- **Untrusted input.** A length, count, or index from OpenRGB, a device, or a file that's used before it's checked.
- **A privacy break.** Personal data in a log, or a network request the user hasn't turned on.
- **A licence break.** A dependency or copied code that doesn't fit GPL-3.0-or-later, or ported code without its notice and source.
- **A platform hazard.** Rust code that calls a shell, builds a path by joining strings, or puts a platform difference outside the one module that owns it.
- **A test that can't fail.** An assertion that holds whatever the code does. [Seeing tests fail](AGENTS.md#seeing-tests-fail) says how to tell.
- **An unpinned tool.** A tool that isn't pinned, or a step that runs one outside the `justfile`.
- **An unsafe workflow.** An action that isn't pinned to a commit, a permission wider than the job needs, or a secret that a pull request from a fork could reach.
- **Weaker rules.** A change to this file or AGENTS.md that drops a rule without saying why.

## Nits

Report at most five, the ones a reader would notice first. Wording is always a Nit.

## Rust

Judge a change in Rust by [the Awesome Humans of Rust conventions](https://awesome-humans.net/rust/llms-simon-mckenna.txt) too, reading each opinion that covers it. Include the house opinions of the `simon-mckenna` profile, which this repository follows. Where this repository's rules differ, they win. A departure is a Nit, unless it's also on the Important list. Quote the opinion's rule.

Read the opinions, and don't judge from memory:

- **With `follow-rust-opinions` installed in your home folder,** read its files under `references/opinions/`. Open each by its full path.
- **Otherwise,** fetch the link above and the opinions it links.
- **When you can do neither,** say so once in your summary.

## Leave out

- Anything a check already fails on, such as formatting, Clippy, or the tests.
- Generated files, such as `Cargo.lock` and `assets/logo/export/`.
- A problem the change didn't introduce or make worse.

## Evidence

Cite the file and line for every finding. Don't infer what code does from its name.
