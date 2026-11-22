//! A read-eval-print loop: `cargo run -p calamus --example repl`.
//!
//! Reads a line at a time, more while a form is unfinished, then
//! evaluates what it read and prints the value or the error. Ctrl-D
//! quits.

use std::io::{self, BufRead, Write};

use calamus::{Reader, Runtime};

fn main() {
    let rt = Runtime::new();
    let mut lines = io::stdin().lock().lines();
    let mut input = String::new();
    loop {
        print!("{}", if input.is_empty() { "> " } else { "  " });
        io::stdout().flush().expect("writing to stdout");
        let Some(line) = lines.next() else {
            println!();
            return;
        };
        input.push_str(&line.expect("reading stdin"));
        input.push('\n');
        if unfinished(&rt, &input) {
            continue;
        }
        match rt.eval_str(&input, None) {
            Ok(value) => println!("{}", rt.prin1(value.get())),
            Err(e) => println!("error: {e}"),
        }
        input.clear();
    }
}

/// Whether `input` ends in the middle of a form.
fn unfinished(rt: &Runtime, input: &str) -> bool {
    let mut reader = Reader::new(rt.heap(), input);
    loop {
        match reader.read() {
            Ok(Some(_)) => {}
            Ok(None) => return false,
            Err(e) => return e.incomplete,
        }
    }
}
