//! Manual check of grammar-constrained generation against a real imported model.
//! Usage: cargo run -p models --example probe_structured -- <data-dir> <model-name-substring> <schema.json> <prompt>
use models::{engine, grammar, library};
use std::path::Path;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let lib = library::open(Path::new(&args[1])).expect("library");
    let model = lib
        .list()
        .into_iter()
        .find(|m| m.model.name.contains(&args[2]) || m.model.path.to_string_lossy().contains(&args[2]))
        .expect("model not found");
    let schema = std::fs::read_to_string(&args[3]).expect("schema");
    let g = if args[3].ends_with(".gbnf") { schema.clone() } else { grammar::from_schema(&schema).expect("grammar") };
    eprintln!("--- grammar ---\n{g}");
    let request = engine::Request {
        model_id: model.model.id.clone(),
        system: "Reply with JSON only.".into(),
        user: args[4].clone(),
        max_tokens: 2048,
        grammar: Some(g),
    };
    match engine::engine().unwrap().generate(request, Default::default()).await {
        Ok(g) => println!("OK {} tokens, {:.1} tok/s\n{}", g.completion_tokens, g.tokens_per_second, g.text),
        Err(e) => println!("ERR {e}"),
    }
}
