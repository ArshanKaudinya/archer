mod csv;

fn main() {
    let rows = [["name", "note"], ["Ada", "likes \"tea\", mostly"]];
    for fields in rows {
        println!("{}", csv::row(&fields));
    }
}
