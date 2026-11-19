# Examples

Run these from the repository root:

- `cargo run -p frame-terminal --example profiles` lists shells without starting them.
- `cargo run -p frame-agent-connectors --example embedded` creates and disposes
  an embedded agent runtime without contacting a provider.
- `cargo run -p frame-agent-connectors --bin frame-agent-server -- --help`
  describes the optional JSONL process entry point.

Runnable Rust example sources live in each crate's `examples/` directory and
ship in its source archive. [Node.js and .NET agent examples](agent-hosts/README.md)
use the locally packed libraries and the same agent protocol. Live provider use requires
explicit host configuration; see the agent package README. Desktop-framework
examples and bridges belong in Frame's host integration packages.
