//! The reference server: the NPLN engine under its default identity and with no game's rules. A game's own server
//! program is this with its `Product` and its `GameRules`.

#[tokio::main]
async fn main() {
    npln_server::run(product::Product::DEFAULT, std::sync::Arc::new(lobby::NoRules)).await
}
