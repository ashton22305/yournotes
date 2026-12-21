//! Fakes of the database and of answering, and the api served on this machine with every fake.

use crate::answering::{Answers, Asking};
use crate::api::{Api, Parts, router};
use crate::chat::{Citation, Conversation, MessageRow, NewCitation, NewMessage, Slot};
use crate::content::{Arrived, FileRow, Notebook, Retitle, TextUnit};
use crate::notes::{Note, VersionRow};
use crate::quizzes::{QuestionRow, Quiz, Sitting, Wanted};
use crate::store::{Doomed, Store, Transaction};
use serde_json::Value;
use std::any::Any;
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use uuid::Uuid;
use yn_answers::answer::Stage;
use yn_answers::grounding::VerifiedAnswer;
use yn_core::config::Limits;
use yn_core::error::{Error, Result};
use yn_core::llm::Chat;
use yn_core::testkit::{FakeBlobs, FakeGateway, FakeQueue};
use yn_fetcher::testkit::FakeFetcher;

pub const TOKEN: &str = "tok";

pub fn id(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

/// The account the fake database says is signed in, unless a test says otherwise.
pub fn me() -> Uuid {
    id(u128::MAX)
}

pub const EPOCH: time::OffsetDateTime = time::OffsetDateTime::UNIX_EPOCH;

fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

type Scripted = Result<Box<dyn Any + Send>>;

#[derive(Default)]
struct StoreState {
    log: Vec<String>,
    script: BTreeMap<&'static str, VecDeque<Scripted>>,
}

/// A database that keeps every call made of it, in order, and answers reads as the test says.
/// What is not committed is, as in the real one, not saved.
#[derive(Clone, Default)]
pub struct FakeStore(Arc<Mutex<StoreState>>);

impl FakeStore {
    /// The next answer of `call`.
    pub fn give<T: Send + 'static>(&self, call: &'static str, answer: T) {
        lock(&self.0).script.entry(call).or_default().push_back(Ok(Box::new(answer)));
    }

    /// The next call of `call` fails.
    pub fn refuse(&self, call: &'static str, error: Error) {
        lock(&self.0).script.entry(call).or_default().push_back(Err(error));
    }

    /// Each call with its arguments.
    pub fn log(&self) -> Vec<String> {
        lock(&self.0).log.clone()
    }

    /// The names of the calls, without their arguments.
    pub fn calls(&self) -> Vec<String> {
        self.log().iter().map(|line| line.split(' ').next().unwrap_or_default().to_owned()).collect()
    }

    fn next(&self, name: &'static str, args: String) -> Option<Scripted> {
        let mut state = lock(&self.0);
        state.log.push(format!("{name} {args}").trim_end().to_owned());
        state.script.get_mut(name).and_then(VecDeque::pop_front)
    }

    fn typed<T: 'static>(name: &str, answer: Scripted) -> Result<T> {
        let answer = answer?.downcast::<T>();
        answer.map(|a| *a).map_err(|_| Error::internal(format!("{name} was given another type")))
    }

    /// A read: the test must have said what it finds.
    fn read<T: 'static>(&self, name: &'static str, args: String) -> Result<T> {
        let unscripted = || Err(Error::internal(format!("nothing was given for {name}")));
        Self::typed(name, self.next(name, args).unwrap_or_else(unscripted))
    }

    /// A write, which succeeds unless the test refused it.
    fn write(&self, name: &'static str, args: String) -> Result<()> {
        self.next(name, args).map_or(Ok(()), |answer| answer.map(|_| ()))
    }
}

impl Store for FakeStore {
    type Tx = FakeTx;

    async fn begin(&self, session: &str) -> Result<FakeTx> {
        self.write("begin", session.to_owned())?;
        Ok(FakeTx(self.clone()))
    }
}

pub struct FakeTx(FakeStore);

impl Transaction for FakeTx {
    async fn commit(self) -> Result<()> {
        self.0.write("commit", String::new())
    }

    async fn account(&mut self) -> Result<Option<Uuid>> {
        let given = self.0.next("account", String::new());
        given.map_or(Ok(Some(me())), |answer| FakeStore::typed("account", answer))
    }

    async fn notebooks(&mut self) -> Result<Vec<Notebook>> {
        self.0.read("notebooks", String::new())
    }

    async fn notebook(&mut self, id: Uuid) -> Result<Option<Notebook>> {
        self.0.read("notebook", format!("{id}"))
    }

    async fn has_notebook(&mut self, id: Uuid) -> Result<bool> {
        self.0.read("has_notebook", format!("{id}"))
    }

    async fn add_notebook(&mut self, account: Uuid, name: &str) -> Result<Uuid> {
        self.0.read("add_notebook", format!("{account} {name}"))
    }

    async fn rename_notebook(&mut self, id: Uuid, name: &str) -> Result<()> {
        self.0.write("rename_notebook", format!("{id} {name}"))
    }

    async fn delete(&mut self, what: Doomed, id: Uuid) -> Result<()> {
        self.0.write("delete", format!("{what:?} {id}"))
    }

    async fn file(&mut self, id: Uuid) -> Result<Option<FileRow>> {
        self.0.read("file", format!("{id}"))
    }

    async fn files(&mut self, notebook: Uuid) -> Result<Vec<FileRow>> {
        self.0.read("files", format!("{notebook}"))
    }

    async fn change_file(&mut self, id: Uuid, change: &Retitle) -> Result<()> {
        self.0.write("change_file", format!("{id} {change:?}"))
    }

    async fn start_upload(&mut self, notebook: Uuid, title: &str, media_type: &str) -> Result<Uuid> {
        self.0.read("start_upload", format!("{notebook} {title} {media_type}"))
    }

    async fn abandon_upload(&mut self, id: Uuid) -> Result<()> {
        self.0.write("abandon_upload", format!("{id}"))
    }

    async fn touch_upload(&mut self, id: Uuid) -> Result<()> {
        self.0.write("touch_upload", format!("{id}"))
    }

    async fn finish_upload(&mut self, id: Uuid, arrived: &Arrived) -> Result<Uuid> {
        self.0.read("finish_upload", format!("{id} {} {}", arrived.size, hex(&arrived.hash)))
    }

    async fn finish_link(&mut self, id: Uuid, media_type: &str, arrived: &Arrived) -> Result<(Option<Uuid>, Uuid)> {
        self.0.read("finish_link", format!("{id} {media_type} {} {}", arrived.size, hex(&arrived.hash)))
    }

    async fn picture_type(&mut self, id: Uuid) -> Result<Option<String>> {
        self.0.read("picture_type", format!("{id}"))
    }

    async fn segments(&mut self, file: Uuid) -> Result<Vec<TextUnit>> {
        self.0.read("segments", format!("{file}"))
    }

    async fn start_link(&mut self, notebook: Uuid, url: &str, title: &str) -> Result<Uuid> {
        self.0.read("start_link", format!("{notebook} {url} {title}"))
    }

    async fn start_refresh(&mut self, link: Uuid) -> Result<Uuid> {
        self.0.read("start_refresh", format!("{link}"))
    }

    async fn link_url(&mut self, link: Uuid) -> Result<String> {
        self.0.read("link_url", format!("{link}"))
    }

    async fn conversations(&mut self, notebook: Uuid) -> Result<Vec<Conversation>> {
        self.0.read("conversations", format!("{notebook}"))
    }

    async fn conversation(&mut self, id: Uuid) -> Result<Option<Conversation>> {
        self.0.read("conversation", format!("{id}"))
    }

    async fn add_conversation(&mut self, account: Uuid, notebook: Uuid) -> Result<Uuid> {
        self.0.read("add_conversation", format!("{account} {notebook}"))
    }

    async fn rename_conversation(&mut self, id: Uuid, title: &str) -> Result<()> {
        self.0.write("rename_conversation", format!("{id} {title}"))
    }

    async fn delete_conversation(&mut self, id: Uuid) -> Result<u64> {
        self.0.read("delete_conversation", format!("{id}"))
    }

    async fn any_ready(&mut self, notebook: Uuid) -> Result<bool> {
        self.0.read("any_ready", format!("{notebook}"))
    }

    async fn next_seq(&mut self, conversation: Uuid) -> Result<i32> {
        self.0.read("next_seq", format!("{conversation}"))
    }

    async fn messages(&mut self, conversation: Uuid, from_seq: i32) -> Result<Vec<MessageRow>> {
        self.0.read("messages", format!("{conversation} {from_seq}"))
    }

    async fn citations(&mut self, conversation: Uuid, from_seq: i32) -> Result<Vec<Citation>> {
        self.0.read("citations", format!("{conversation} {from_seq}"))
    }

    async fn take_numbers(&mut self, conversation: Uuid, title: &str) -> Result<Option<i32>> {
        self.0.read("take_numbers", format!("{conversation} {title}"))
    }

    async fn insert_message(&mut self, at: Slot, message: NewMessage) -> Result<Uuid> {
        let body = serde_json::to_string(&message.body).map_err(Error::internal)?;
        let Slot { account, notebook, conversation, seq } = at;
        let place = format!("{account} {notebook} {conversation} {seq}");
        self.0.read("insert_message", format!("{place} {} {:?} {body}", message.role, message.outcome))
    }

    async fn insert_citation(&mut self, at: Slot, message: Uuid, cited: NewCitation) -> Result<()> {
        let NewCitation { number, file, version, location, picture } = cited;
        let location = serde_json::to_string(&location).map_err(Error::internal)?;
        let what = format!("{number} {file:?} {version:?} {location} {picture:?}");
        self.0.write("insert_citation", format!("{} {message} {what}", at.seq))
    }

    async fn notes(&mut self, notebook: Uuid) -> Result<Vec<Note>> {
        self.0.read("notes", format!("{notebook}"))
    }

    async fn note(&mut self, id: Uuid) -> Result<Option<Note>> {
        self.0.read("note", format!("{id}"))
    }

    async fn create_note(&mut self, notebook: Uuid, title: &str, body: &str) -> Result<(Uuid, Uuid)> {
        self.0.read("create_note", format!("{notebook} {title} {body}"))
    }

    async fn save_note(&mut self, id: Uuid, title: &str, body: &str) -> Result<Option<Uuid>> {
        self.0.read("save_note", format!("{id} {title} {body}"))
    }

    async fn note_version(&mut self, version: Uuid, note: Uuid) -> Result<Option<VersionRow>> {
        self.0.read("note_version", format!("{version} {note}"))
    }

    async fn quizzes(&mut self, notebook: Uuid) -> Result<Vec<Quiz>> {
        self.0.read("quizzes", format!("{notebook}"))
    }

    async fn quiz(&mut self, id: Uuid) -> Result<Option<Quiz>> {
        self.0.read("quiz", format!("{id}"))
    }

    async fn create_quiz(&mut self, notebook: Uuid, wanted: &Wanted, title_chars: i32) -> Result<(Uuid, Uuid)> {
        self.0.read("create_quiz", format!("{notebook} {wanted:?} {title_chars}"))
    }

    async fn sittings(&mut self, quiz: Uuid) -> Result<Vec<Sitting>> {
        self.0.read("sittings", format!("{quiz}"))
    }

    async fn begin_attempt(&mut self, quiz: Uuid) -> Result<Option<Uuid>> {
        self.0.read("begin_attempt", format!("{quiz}"))
    }

    async fn attempt_quiz(&mut self, attempt: Uuid) -> Result<Option<(Uuid, String)>> {
        self.0.read("attempt_quiz", format!("{attempt}"))
    }

    async fn questions(&mut self, attempt: Uuid) -> Result<Vec<QuestionRow>> {
        self.0.read("questions", format!("{attempt}"))
    }

    async fn quiz_citations(&mut self, attempt: Uuid) -> Result<Vec<Citation>> {
        self.0.read("quiz_citations", format!("{attempt}"))
    }

    async fn option_count(&mut self, attempt: Uuid, question: Uuid) -> Result<Option<i32>> {
        self.0.read("option_count", format!("{attempt} {question}"))
    }

    async fn respond(&mut self, attempt: Uuid, question: Uuid, choice: i32) -> Result<u64> {
        self.0.read("respond", format!("{attempt} {question} {choice}"))
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What answering was asked.
#[derive(Clone)]
pub struct Question {
    pub session: String,
    pub notebook: Uuid,
    pub text: String,
    pub history: Vec<String>,
    pub context_size: usize,
    pub vision: bool,
}

#[derive(Default)]
struct AnswerState {
    asked: Vec<Question>,
    script: VecDeque<Result<VerifiedAnswer>>,
    given_up: usize,
}

/// Answers what the test says. With nothing to say it never finishes, and counts the times it is
/// given up.
#[derive(Clone, Default)]
pub struct FakeAnswers(Arc<Mutex<AnswerState>>);

impl FakeAnswers {
    pub fn give(&self, answer: Result<VerifiedAnswer>) {
        lock(&self.0).script.push_back(answer);
    }

    pub fn asked(&self) -> Vec<Question> {
        lock(&self.0).asked.clone()
    }

    pub fn given_up(&self) -> usize {
        lock(&self.0).given_up
    }
}

struct GivenUp(Arc<Mutex<AnswerState>>);

impl Drop for GivenUp {
    fn drop(&mut self) {
        lock(&self.0).given_up += 1;
    }
}

impl Answers for FakeAnswers {
    async fn answer<C: Chat>(
        &self,
        asking: Asking<'_>,
        _model: &C,
        progress: impl Fn(Stage, Option<usize>) + Send + Sync,
    ) -> Result<VerifiedAnswer> {
        let Asking { info, question, .. } = asking;
        let (session, text) = (question.session.to_owned(), question.text.to_owned());
        let (notebook, history) = (question.notebook, question.history);
        let (context_size, vision) = (info.context_size, info.vision);
        lock(&self.0).asked.push(Question { session, notebook, text, history, context_size, vision });
        progress(Stage::Reading, Some(2));
        let scripted = lock(&self.0).script.pop_front();
        if let Some(answer) = scripted {
            return answer;
        }
        let _given_up = GivenUp(self.0.clone());
        std::future::pending().await
    }
}

pub struct Fakes;

impl Parts for Fakes {
    type Store = FakeStore;
    type Blobs = FakeBlobs;
    type Queue = FakeQueue;
    type Gateway = FakeGateway;
    type Fetcher = FakeFetcher;
    type Answers = FakeAnswers;
}

/// The api on a port of this machine, and every fake behind it.
pub struct Served {
    pub store: FakeStore,
    pub blobs: FakeBlobs,
    pub queue: FakeQueue,
    pub gateway: FakeGateway,
    pub fetcher: FakeFetcher,
    pub answers: FakeAnswers,
    pub limits: Limits,
    pub http: reqwest::Client,
    base: String,
}

pub async fn served() -> Served {
    served_with(|_| {}).await
}

/// The same, with some limits changed.
pub async fn served_with(change: impl FnOnce(&mut Limits)) -> Served {
    let mut limits = Limits::defaults().unwrap();
    change(&mut limits);
    let (store, answers) = (FakeStore::default(), FakeAnswers::default());
    let (blobs, queue) = (FakeBlobs::default(), FakeQueue::default());
    let (gateway, fetcher) = (FakeGateway::default(), FakeFetcher::default());
    let state = Api::<Fakes> {
        limits: limits.clone(),
        store: store.clone(),
        blobs: blobs.clone(),
        queue: queue.clone(),
        gateway: gateway.clone(),
        fetcher: fetcher.clone(),
        answers: answers.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = router(Arc::new(state));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::new();
    Served { store, blobs, queue, gateway, fetcher, answers, limits, http, base }
}

impl Served {
    /// A request of a signed-in person.
    pub fn request(&self, method: &str, path: &str) -> reqwest::RequestBuilder {
        let request = self.http.request(method.parse().unwrap(), format!("{}{path}", self.base));
        request.header("cookie", format!("{}={TOKEN}", yn_core::web::SESSION_COOKIE))
    }

    pub async fn send(&self, request: reqwest::RequestBuilder) -> (u16, Value) {
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        let body = response.bytes().await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    pub async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let request = self.request(method, path);
        self.send(match body {
            Some(body) => request.json(&body),
            None => request,
        })
        .await
    }
}
