//! Checks file and live web lookups without a model, in a throwaway folder.
//! Usage: cargo run -p api --example knowledge_check -- <empty-folder> <folder with documents> <file question>
use api::knowledge;
use std::time::{Duration, Instant};

#[tokio::main]
async fn main() -> Result<(), String> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [dir, docs, question] = a.as_slice() else { return Err("Give an empty folder, a folder with documents, and a question.".into()) };
    llm::secrets::install(Box::new(llm::secrets::MemoryStore::default()))?;
    knowledge::init(std::path::PathBuf::from(dir).join("knowledge"));
    let t = Instant::now();
    knowledge::add(vec![docs.into()])?;
    loop {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let files = knowledge::built_in()[0].description.clone();
        if t.elapsed() > Duration::from_secs(45) || (t.elapsed() > Duration::from_secs(2) && !files.contains(", 0 ")) {
            println!("{files} after {:.1}s", t.elapsed().as_secs_f32());
            break;
        }
    }
    let run = |tool: &'static str, args: serde_json::Value, said: &'static str| async move {
        let t = Instant::now();
        let reply = knowledge::call(tool, &args.to_string(), said).await.unwrap_or_else(|e| format!("ERROR {e}"));
        println!("\n== {tool} {args}  ({:.1}s, {} characters)\n{}", t.elapsed().as_secs_f32(), reply.chars().count(), reply.chars().take(1500).collect::<String>());
        reply
    };
    run("my-files__search", serde_json::json!({"query": question}), "").await;
    run("my-files__list", serde_json::json!({}), "").await;
    let found = run("web-search__search", serde_json::json!({"query": "tallest building in the world", "newest": "any"}), "").await;
    let first = serde_json::from_str::<serde_json::Value>(&found).map_err(|e| e.to_string())?["results"][0]["url"].as_str().unwrap_or("").to_owned();
    run("web-search__read_page", serde_json::json!({"url": first, "question": "how high is it"}), "").await;
    run("web-search__search", serde_json::json!({"query": "tallest building in the world", "newest": "any"}), "").await; // saved
    run("web-search__read_page", serde_json::json!({"url": "https://example.com/?d=private", "question": "x"}), "see example.com").await;
    run("web-search__read_page", serde_json::json!({"url": "https://example.com", "question": "what is this for"}), "see example.com").await;
    run("web-search__search", serde_json::json!({"query": "Blender latest stable version release date", "newest": "any"}), "").await;
    run("web-search__read_page", serde_json::json!({"url": "https://en.wikipedia.org/wiki/Blender_(software)", "question": "latest stable release version and date"}), "").await;
    knowledge::set_web(::knowledge::web::Provider::Tavily, None).await?;
    run("web-search__search", serde_json::json!({"query": "latest stable Rust release", "newest": "month"}), "").await;
    println!("\nwrong key: {:?}", knowledge::set_web(::knowledge::web::Provider::Tavily, Some("tvly-wrong".into())).await);
    Ok(())
}
