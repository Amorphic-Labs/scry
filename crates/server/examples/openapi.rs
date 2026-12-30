//! Prints the OpenAPI document; `just openapi` writes it to `web/packages/api/openapi.json`.

#[expect(clippy::print_stdout, reason = "the document is this program's output")]
fn main() {
    let json = scry_server::openapi()
        .to_pretty_json()
        .expect("the document serializes");
    println!("{json}");
}
