use std::io::{self, Read};

fn main() -> io::Result<()> {
    let mut text = String::new();
    io::stdin().read_to_string(&mut text)?;
    for word in wordlist::unique_words(&text) {
        println!("{word}");
    }
    Ok(())
}
