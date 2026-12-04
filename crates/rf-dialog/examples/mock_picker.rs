//! The stand-in picker for manual runs. Its logic lives in `tests/support/mock_picker.rs`, so
//! the `semantics` integration test can re-run its own binary with `--pick` as the picker.
//!
//! `cargo run -p rf-dialog --example mock_picker -- --pick <pipe>`

#[path = "../tests/support/mock_picker.rs"]
mod mock_picker;

fn main() {
    mock_picker::run();
}
