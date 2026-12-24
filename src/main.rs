//! The command line version.

fn main() {
    for name in multicoder::source::list_drivers() {
        println!("{name}");
    }
}
