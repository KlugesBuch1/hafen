use axum::{Router, response::Html, routing::get};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let app = Router::new().route("/", get(async || Html(include_str!("index.html"))));
    let listener = TcpListener::bind(("127.0.0.1", 4700)).await?;
    println!("hafen on http://{}", listener.local_addr()?);
    axum::serve(listener, app).await
}
