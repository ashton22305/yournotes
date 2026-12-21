//! Hand-written fakes of the services behind `BlobStore`, `JobQueue`, `Embeddings`, `ModelGateway`
//! and `Parse`. A clone shares its state, so a test keeps one, hands the other to the service and
//! looks afterwards at what was saved and sent. Another crate's tests get them with the `testkit`
//! feature as a dev-dependency.

use crate::error::{Dependency, Error, Result};
use crate::llm::{Chat, ChatReply, ChatRequest, Embeddings};
use crate::model_client::{Model, ModelGateway, ModelInfo};
use crate::parsing::{Parse, Parsed};
use crate::storage::{BlobStore, JobQueue, Message};
use bytes::Bytes;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a fake is to answer, in order.
struct Script<T>(Mutex<VecDeque<Result<T>>>);

impl<T> Default for Script<T> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<T> Script<T> {
    fn push(&self, answer: Result<T>) {
        lock(&self.0).push_back(answer);
    }

    /// The next answer. A call the test did not provide for fails as that service being down.
    fn next(&self, service: Dependency) -> Result<T> {
        lock(&self.0).pop_front().unwrap_or_else(|| Err(Error::unavailable(service)))
    }
}

/// The operations a test has made fail.
#[derive(Default)]
struct Broken(Mutex<BTreeSet<&'static str>>);

impl Broken {
    fn check(&self, operation: &str) -> Result<()> {
        if lock(&self.0).contains(operation) {
            return Err(Error::unavailable(Dependency::FileStore));
        }
        Ok(())
    }
}

#[derive(Default)]
struct BlobState {
    blocks: Mutex<BTreeMap<(String, u32), Bytes>>,
    files: Mutex<BTreeMap<String, Bytes>>,
    deleted: Mutex<Vec<String>>,
    broken: Broken,
}

/// A file store in memory. As with the real one, a file is not there until its blocks are committed.
#[derive(Clone, Default)]
pub struct FakeBlobs(Arc<BlobState>);

impl FakeBlobs {
    /// Makes one operation fail from now on: "create_container", "put_block", "commit", "get" or
    /// "delete".
    pub fn fail(&self, operation: &'static str) {
        lock(&self.0.broken.0).insert(operation);
    }

    pub fn hold(&self, name: &str, data: impl Into<Bytes>) {
        lock(&self.0.files).insert(name.to_owned(), data.into());
    }

    pub fn file(&self, name: &str) -> Option<Bytes> {
        lock(&self.0.files).get(name).cloned()
    }

    pub fn names(&self) -> Vec<String> {
        lock(&self.0.files).keys().cloned().collect()
    }

    /// Every name asked to be deleted, whether it was there or not.
    pub fn deleted(&self) -> Vec<String> {
        lock(&self.0.deleted).clone()
    }
}

impl BlobStore for FakeBlobs {
    async fn create_container(&self) -> Result<()> {
        self.0.broken.check("create_container")
    }

    async fn put_block(&self, name: &str, number: u32, data: Bytes) -> Result<()> {
        self.0.broken.check("put_block")?;
        lock(&self.0.blocks).insert((name.to_owned(), number), data);
        Ok(())
    }

    async fn commit(&self, name: &str, blocks: u32) -> Result<()> {
        self.0.broken.check("commit")?;
        let held = lock(&self.0.blocks);
        let mut file = Vec::new();
        for number in 0..blocks {
            let block = held.get(&(name.to_owned(), number));
            file.extend_from_slice(block.ok_or_else(|| Error::internal("a block was never uploaded"))?);
        }
        self.hold(name, file);
        Ok(())
    }

    async fn get(&self, name: &str) -> Result<reqwest::Response> {
        self.0.broken.check("get")?;
        let file = self.file(name).ok_or_else(Error::not_found)?;
        Ok(axum::http::Response::new(file).into())
    }

    async fn delete(&self, name: &str) -> Result<()> {
        self.0.broken.check("delete")?;
        lock(&self.0.deleted).push(name.to_owned());
        lock(&self.0.files).remove(name);
        Ok(())
    }
}

#[derive(Default)]
struct QueueState {
    sent: Mutex<Vec<String>>,
    waiting: Mutex<VecDeque<String>>,
    deleted: Mutex<Vec<String>>,
    broken: Broken,
}

/// A queue in memory. What is sent is waiting to be received, once; a message's id is its text.
#[derive(Clone, Default)]
pub struct FakeQueue(Arc<QueueState>);

impl FakeQueue {
    /// Makes one operation fail from now on: "create", "send", "receive" or "delete".
    pub fn fail(&self, operation: &'static str) {
        lock(&self.0.broken.0).insert(operation);
    }

    pub fn sent(&self) -> Vec<String> {
        lock(&self.0.sent).clone()
    }

    /// The ids of the messages deleted.
    pub fn deleted(&self) -> Vec<String> {
        lock(&self.0.deleted).clone()
    }
}

impl JobQueue for FakeQueue {
    async fn create(&self) -> Result<()> {
        self.0.broken.check("create")
    }

    async fn send(&self, text: &str) -> Result<()> {
        self.0.broken.check("send")?;
        lock(&self.0.sent).push(text.to_owned());
        lock(&self.0.waiting).push_back(text.to_owned());
        Ok(())
    }

    async fn receive(&self, _hide_seconds: u32) -> Result<Option<Message>> {
        self.0.broken.check("receive")?;
        let next = lock(&self.0.waiting).pop_front();
        Ok(next.map(|id| Message { receipt: format!("receipt-{id}"), id }))
    }

    async fn delete(&self, message: &Message) -> Result<()> {
        self.0.broken.check("delete")?;
        lock(&self.0.deleted).push(message.id.clone());
        Ok(())
    }
}

#[derive(Default)]
struct EmbeddingState {
    asked: Mutex<Vec<Vec<String>>>,
    answers: Script<Vec<Vec<f32>>>,
}

/// An embedding model called "fake-embedding": every input gets the vector `[1.0, 0.0]`, unless the
/// test has said what comes next.
#[derive(Clone, Default)]
pub struct FakeEmbeddings(Arc<EmbeddingState>);

impl FakeEmbeddings {
    pub fn answer(&self, answer: Result<Vec<Vec<f32>>>) {
        self.0.answers.push(answer);
    }

    /// The inputs of every call.
    pub fn asked(&self) -> Vec<Vec<String>> {
        lock(&self.0.asked).clone()
    }
}

impl Embeddings for FakeEmbeddings {
    fn model(&self) -> &str {
        "fake-embedding"
    }

    async fn embed(&self, inputs: &[String], _timeout: Duration) -> Result<Vec<Vec<f32>>> {
        lock(&self.0.asked).push(inputs.to_vec());
        let scripted = lock(&self.0.answers.0).pop_front();
        scripted.unwrap_or_else(|| Ok(inputs.iter().map(|_| vec![1.0, 0.0]).collect()))
    }
}

/// Who a model was asked for.
#[derive(Clone, Debug, PartialEq)]
pub enum Asker {
    Session(String),
    Job { lease: String, timeout: Duration },
}

#[derive(Default)]
struct ModelState {
    askers: Mutex<Vec<Asker>>,
    requests: Mutex<Vec<ChatRequest>>,
    replies: Script<ChatReply>,
    info: Script<ModelInfo>,
}

/// The gateway and the models behind it: every caller reaches this same script. It is also the
/// model itself, for code that takes a `Chat`.
#[derive(Clone, Default)]
pub struct FakeGateway(Arc<ModelState>);

impl FakeGateway {
    pub fn reply(&self, reply: Result<ChatReply>) {
        self.0.replies.push(reply);
    }

    /// A whole reply with this text.
    pub fn say(&self, content: &str) {
        self.reply(Ok(ChatReply { content: content.into(), truncated: false }));
    }

    pub fn describe(&self, info: Result<ModelInfo>) {
        self.0.info.push(info);
    }

    pub fn askers(&self) -> Vec<Asker> {
        lock(&self.0.askers).clone()
    }

    pub fn requests(&self) -> Vec<ChatRequest> {
        lock(&self.0.requests).clone()
    }

    fn asked_by(&self, asker: Asker) -> Self {
        lock(&self.0.askers).push(asker);
        self.clone()
    }
}

impl Chat for FakeGateway {
    async fn chat(&self, request: ChatRequest) -> Result<ChatReply> {
        lock(&self.0.requests).push(request);
        self.0.replies.next(Dependency::Gateway)
    }
}

impl Model for FakeGateway {
    async fn info(&self) -> Result<ModelInfo> {
        self.0.info.next(Dependency::Gateway)
    }
}

impl ModelGateway for FakeGateway {
    type Model = Self;

    fn for_session(&self, session: &str) -> Self {
        self.asked_by(Asker::Session(session.to_owned()))
    }

    fn for_job(&self, lease: &str, timeout: Duration) -> Self {
        self.asked_by(Asker::Job { lease: lease.to_owned(), timeout })
    }
}

/// A file the parser was given.
#[derive(Clone, Debug, PartialEq)]
pub struct Read {
    pub media_type: String,
    pub file: Vec<u8>,
}

#[derive(Default)]
struct ParserState {
    read: Mutex<Vec<Read>>,
    answers: Script<Parsed>,
}

/// A parser that answers what the test says it will.
#[derive(Clone, Default)]
pub struct FakeParser(Arc<ParserState>);

impl FakeParser {
    pub fn answer(&self, answer: Result<Parsed>) {
        self.0.answers.push(answer);
    }

    pub fn read(&self) -> Vec<Read> {
        lock(&self.0.read).clone()
    }
}

impl Parse for FakeParser {
    async fn parse(&self, media_type: &str, file: Vec<u8>, _timeout: Duration) -> Result<Parsed> {
        lock(&self.0.read).push(Read { media_type: media_type.to_owned(), file });
        self.0.answers.next(Dependency::Parser)
    }
}

/// A real HTTP server on this machine, for this crate's tests of the clients themselves.
#[cfg(test)]
pub(crate) mod server {
    use axum::Router;
    use axum::body::Bytes;
    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    pub(crate) struct Seen {
        pub method: String,
        pub uri: String,
        pub headers: HeaderMap,
        pub body: String,
    }

    impl Seen {
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers.get(name).and_then(|v| v.to_str().ok())
        }
    }

    pub(crate) type Log = Arc<Mutex<Vec<Seen>>>;

    pub(crate) async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{at}")
    }

    /// Answers every request as `reply` says, and keeps what was asked.
    pub(crate) async fn recording<F>(reply: F) -> (String, Log)
    where
        F: Fn(&Seen) -> (StatusCode, String) + Clone + Send + Sync + 'static,
    {
        let log = Log::default();
        let kept = log.clone();
        let router = Router::new().fallback(move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
            let body = String::from_utf8_lossy(&body).into_owned();
            let seen = Seen { method: method.to_string(), uri: uri.to_string(), headers, body };
            let answer = reply(&seen);
            kept.lock().unwrap().push(seen);
            async move { answer }
        });
        (serve(router).await, log)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Code;
    use crate::location::Unit;

    fn code<T>(result: Result<T>) -> Code {
        result.err().expect("an error").code
    }

    async fn text(blobs: &FakeBlobs, name: &str) -> String {
        blobs.get(name).await.unwrap().text().await.unwrap()
    }

    #[tokio::test]
    async fn a_file_is_in_the_fake_store_once_its_blocks_are_committed_and_until_it_is_deleted() {
        let blobs = FakeBlobs::default();
        let service = blobs.clone();
        service.create_container().await.unwrap();
        service.put_block("a", 0, "one ".into()).await.unwrap();
        service.put_block("a", 1, "two".into()).await.unwrap();
        assert_eq!(code(service.get("a").await), Code::NotFound);
        service.commit("a", 2).await.unwrap();
        service.put("b", "whole".into()).await.unwrap();
        assert_eq!(text(&blobs, "a").await, "one two");
        assert_eq!(blobs.file("b").unwrap(), "whole");
        assert_eq!(blobs.names(), ["a", "b"]);
        assert_eq!(code(service.commit("c", 1).await), Code::Internal);
        service.delete("a").await.unwrap();
        service.delete("never").await.unwrap();
        assert_eq!((blobs.names(), blobs.deleted()), (vec!["b".to_owned()], vec!["a".to_owned(), "never".to_owned()]));
    }

    #[tokio::test]
    async fn each_operation_of_the_fake_store_can_be_made_to_fail() {
        let blobs = FakeBlobs::default();
        blobs.hold("a", "x");
        for operation in ["create_container", "put_block", "commit", "get", "delete"] {
            blobs.fail(operation);
        }
        assert_eq!(code(blobs.create_container().await), Code::Unavailable);
        assert_eq!(code(blobs.put_block("a", 0, "y".into()).await), Code::Unavailable);
        assert_eq!(code(blobs.commit("a", 0).await), Code::Unavailable);
        assert_eq!(code(blobs.get("a").await), Code::Unavailable);
        assert_eq!(code(blobs.delete("a").await), Code::Unavailable);
        assert_eq!((blobs.file("a").unwrap().len(), blobs.deleted().len()), (1, 0));
    }

    #[tokio::test]
    async fn what_is_sent_to_the_fake_queue_is_received_once_and_deleted_by_its_message() {
        let queue = FakeQueue::default();
        queue.create().await.unwrap();
        queue.send("job").await.unwrap();
        let message = queue.receive(30).await.unwrap().unwrap();
        assert_eq!((message.id.as_str(), message.receipt.as_str()), ("job", "receipt-job"));
        assert!(queue.receive(30).await.unwrap().is_none());
        queue.delete(&message).await.unwrap();
        assert_eq!((queue.sent(), queue.deleted()), (vec!["job".to_owned()], vec!["job".to_owned()]));
        for operation in ["create", "send", "receive", "delete"] {
            queue.fail(operation);
        }
        assert_eq!(code(queue.create().await), Code::Unavailable);
        assert_eq!(code(queue.send("more").await), Code::Unavailable);
        assert_eq!(code(queue.receive(30).await), Code::Unavailable);
        assert_eq!(code(queue.delete(&message).await), Code::Unavailable);
    }

    #[tokio::test]
    async fn the_fake_embedder_gives_a_vector_to_every_input_unless_told_otherwise() {
        let embedder = FakeEmbeddings::default();
        assert_eq!(embedder.model(), "fake-embedding");
        let inputs = ["a".to_owned(), "b".to_owned()];
        let second = Duration::from_secs(1);
        embedder.answer(Err(Error::unavailable(Dependency::Embedder)));
        assert_eq!(code(embedder.embed(&inputs, second).await), Code::Unavailable);
        assert_eq!(embedder.embed(&inputs, second).await.unwrap(), [[1.0, 0.0], [1.0, 0.0]]);
        assert_eq!(embedder.asked(), [inputs.to_vec(), inputs.to_vec()]);
    }

    #[tokio::test]
    async fn the_fake_gateway_answers_in_order_and_keeps_who_asked_what() {
        let gateway = FakeGateway::default();
        gateway.say("first");
        gateway.reply(Ok(ChatReply { content: "cut".into(), truncated: true }));
        gateway.describe(Ok(ModelInfo { context_size: 9, vision: true }));
        let person = gateway.for_session("s");
        let job = gateway.for_job("l", Duration::from_secs(2));
        let ask = || ChatRequest::new("system", "user".into(), 1, None);
        let first = person.chat(ask()).await.unwrap();
        let second = job.chat(ask()).await.unwrap();
        assert_eq!((first.content.as_str(), first.truncated, second.truncated), ("first", false, true));
        assert_eq!(code(job.chat(ask()).await), Code::Unavailable);
        let info = person.info().await.unwrap();
        assert_eq!((info.context_size, info.vision), (9, true));
        assert_eq!(code(person.info().await), Code::Unavailable);
        let job = Asker::Job { lease: "l".into(), timeout: Duration::from_secs(2) };
        assert_eq!(gateway.askers(), [Asker::Session("s".into()), job]);
        assert_eq!(gateway.requests().len(), 3);
    }

    #[tokio::test]
    async fn the_fake_parser_answers_what_it_was_told_and_keeps_the_files_it_was_given() {
        let parser = FakeParser::default();
        let units: Vec<Unit> = vec![];
        parser.answer(Ok(Parsed { producer: "p".into(), units, media_type: None, pictures: vec![] }));
        let second = Duration::from_secs(1);
        assert_eq!(parser.parse("text/plain", vec![7], second).await.unwrap().producer, "p");
        assert_eq!(code(parser.parse("text/plain", vec![], second).await), Code::Unavailable);
        assert_eq!(parser.read()[0], Read { media_type: "text/plain".into(), file: vec![7] });
    }
}
