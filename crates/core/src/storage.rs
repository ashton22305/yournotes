//! Azure Blob Storage and Storage Queue over their REST APIs with Shared Key signing. Locally the
//! same calls go to Azurite.

use crate::error::{Dependency, Error, Result};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use bytes::Bytes;
use hmac::{Hmac, KeyInit, Mac};
use reqwest::{Method, StatusCode, Url};
use sha2::Sha256;
use std::future::Future;

#[derive(Clone)]
pub struct Account {
    name: String,
    key: Vec<u8>,
    http: reqwest::Client,
}

impl Account {
    pub fn new(name: &str, key_base64: &str) -> Result<Self> {
        Ok(Self {
            name: name.to_owned(),
            key: BASE64.decode(key_base64).map_err(|_| Error::internal("storage key is not base64"))?,
            http: reqwest::Client::new(),
        })
    }

    /// The signed resource: the path and the sorted query, each parameter on its own line.
    fn resource(&self, url: &Url) -> String {
        let mut resource = format!("/{}{}", self.name, url.path());
        let mut query: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        query.sort();
        for (k, v) in &query {
            resource.push_str(&format!("\n{}:{v}", k.to_lowercase()));
        }
        resource
    }

    /// The date of a call and its signature.
    fn sign(&self, method: &Method, url: &Url, content_type: &str, length: usize) -> Result<(String, String)> {
        let format = time::macros::format_description!(
            "[weekday repr:short], [day] [month repr:short] [year] [hour]:[minute]:[second] GMT"
        );
        let date = time::OffsetDateTime::now_utc().format(format).map_err(Error::internal)?;
        let length = if length == 0 { String::new() } else { length.to_string() };
        let resource = self.resource(url);
        let to_sign = format!(
            "{method}\n\n\n{length}\n\n{content_type}\n\n\n\n\n\n\nx-ms-date:{date}\nx-ms-version:2021-08-06\n{resource}"
        );
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).map_err(Error::internal)?;
        mac.update(to_sign.as_bytes());
        Ok((date, BASE64.encode(mac.finalize().into_bytes())))
    }

    async fn call(&self, method: Method, url: Url, content_type: &str, body: Bytes) -> Result<reqwest::Response> {
        let (date, signature) = self.sign(&method, &url, content_type, body.len())?;
        let mut request = self
            .http
            .request(method.clone(), url)
            .header("x-ms-date", date)
            .header("x-ms-version", "2021-08-06")
            .header("authorization", format!("SharedKey {}:{signature}", self.name));
        if !content_type.is_empty() {
            request = request.header("content-type", content_type);
        }
        // Azure requires a length on every write, also an empty one.
        if method != Method::GET && method != Method::DELETE {
            request = request.header("content-length", body.len()).body(body);
        }
        request.send().await.map_err(|_| Error::unavailable(Dependency::FileStore))
    }

    fn check(response: &reqwest::Response, also: &[StatusCode]) -> Result<()> {
        let status = response.status();
        if status.is_success() || also.contains(&status) {
            return Ok(());
        }
        if status.is_server_error() {
            return Err(Error::unavailable(Dependency::FileStore));
        }
        Err(Error::internal(format!("file store answered {status}")))
    }
}

fn join(base: &str, parts: &[&str], query: &[(&str, &str)]) -> Result<Url> {
    let mut url = Url::parse(base).map_err(Error::internal)?;
    url.path_segments_mut().map_err(|()| Error::internal("bad storage URL"))?.pop_if_empty().extend(parts);
    for (k, v) in query {
        url.query_pairs_mut().append_pair(k, v);
    }
    Ok(url)
}

/// The file store, as the services use it. `Blobs` is the real one; `testkit::FakeBlobs` stands in
/// for it in tests.
pub trait BlobStore: Send + Sync {
    fn create_container(&self) -> impl Future<Output = Result<()>> + Send;

    /// Uploads block `number` of a blob. Nothing is visible until `commit`.
    fn put_block(&self, name: &str, number: u32, data: Bytes) -> impl Future<Output = Result<()>> + Send;

    fn commit(&self, name: &str, blocks: u32) -> impl Future<Output = Result<()>> + Send;

    /// A small file, stored in one piece.
    fn put(&self, name: &str, data: Bytes) -> impl Future<Output = Result<()>> + Send {
        async move {
            self.put_block(name, 0, data).await?;
            self.commit(name, 1).await
        }
    }

    fn get(&self, name: &str) -> impl Future<Output = Result<reqwest::Response>> + Send;

    fn delete(&self, name: &str) -> impl Future<Output = Result<()>> + Send;
}

#[derive(Clone)]
pub struct Blobs {
    account: Account,
    base: String,
    container: String,
}

impl Blobs {
    pub fn new(account: Account, base: &str, container: &str) -> Self {
        Self { account, base: base.into(), container: container.into() }
    }
}

impl BlobStore for Blobs {
    async fn create_container(&self) -> Result<()> {
        let url = join(&self.base, &[&self.container], &[("restype", "container")])?;
        let r = self.account.call(Method::PUT, url, "", Bytes::new()).await?;
        Account::check(&r, &[StatusCode::CONFLICT])
    }

    async fn put_block(&self, name: &str, number: u32, data: Bytes) -> Result<()> {
        let id = BASE64.encode(format!("{number:08}"));
        let url = join(&self.base, &[&self.container, name], &[("comp", "block"), ("blockid", &id)])?;
        let r = self.account.call(Method::PUT, url, "application/octet-stream", data).await?;
        Account::check(&r, &[])
    }

    async fn commit(&self, name: &str, blocks: u32) -> Result<()> {
        let list: String =
            (0..blocks).map(|n| format!("<Latest>{}</Latest>", BASE64.encode(format!("{n:08}")))).collect();
        let body = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><BlockList>{list}</BlockList>");
        let url = join(&self.base, &[&self.container, name], &[("comp", "blocklist")])?;
        let r = self.account.call(Method::PUT, url, "application/xml", body.into()).await?;
        Account::check(&r, &[])
    }

    async fn get(&self, name: &str) -> Result<reqwest::Response> {
        let url = join(&self.base, &[&self.container, name], &[])?;
        let r = self.account.call(Method::GET, url, "", Bytes::new()).await?;
        if r.status() == StatusCode::NOT_FOUND {
            return Err(Error::not_found());
        }
        Account::check(&r, &[])?;
        Ok(r)
    }

    async fn delete(&self, name: &str) -> Result<()> {
        let url = join(&self.base, &[&self.container, name], &[])?;
        let r = self.account.call(Method::DELETE, url, "", Bytes::new()).await?;
        Account::check(&r, &[StatusCode::NOT_FOUND])
    }
}

/// The job queue, as the services use it. `Queue` is the real one; `testkit::FakeQueue` stands in
/// for it in tests.
pub trait JobQueue: Send + Sync {
    fn create(&self) -> impl Future<Output = Result<()>> + Send;

    fn send(&self, text: &str) -> impl Future<Output = Result<()>> + Send;

    /// One message, hidden from others for `hide_seconds`.
    fn receive(&self, hide_seconds: u32) -> impl Future<Output = Result<Option<Message>>> + Send;

    fn delete(&self, message: &Message) -> impl Future<Output = Result<()>> + Send;
}

#[derive(Clone)]
pub struct Queue {
    account: Account,
    base: String,
    name: String,
}

pub struct Message {
    pub id: String,
    pub receipt: String,
}

fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let (_, rest) = xml.split_once(&format!("<{name}>"))?;
    let (inner, _) = rest.split_once(&format!("</{name}>"))?;
    Some(inner)
}

impl Queue {
    pub fn new(account: Account, base: &str, name: &str) -> Self {
        Self { account, base: base.into(), name: name.into() }
    }
}

impl JobQueue for Queue {
    async fn create(&self) -> Result<()> {
        let url = join(&self.base, &[&self.name], &[])?;
        let r = self.account.call(Method::PUT, url, "", Bytes::new()).await?;
        Account::check(&r, &[StatusCode::CONFLICT])
    }

    async fn send(&self, text: &str) -> Result<()> {
        let body = format!("<QueueMessage><MessageText>{}</MessageText></QueueMessage>", BASE64.encode(text));
        let url = join(&self.base, &[&self.name, "messages"], &[])?;
        let r = self.account.call(Method::POST, url, "application/xml", body.into()).await?;
        Account::check(&r, &[])
    }

    async fn receive(&self, hide_seconds: u32) -> Result<Option<Message>> {
        let hide = hide_seconds.to_string();
        let url = join(&self.base, &[&self.name, "messages"], &[("visibilitytimeout", &hide)])?;
        let r = self.account.call(Method::GET, url, "", Bytes::new()).await?;
        Account::check(&r, &[])?;
        let xml = r.text().await.map_err(|_| Error::unavailable(Dependency::FileStore))?;
        Ok(tag(&xml, "MessageId")
            .zip(tag(&xml, "PopReceipt"))
            .map(|(id, receipt)| Message { id: id.into(), receipt: receipt.into() }))
    }

    async fn delete(&self, message: &Message) -> Result<()> {
        let url = join(&self.base, &[&self.name, "messages", &message.id], &[("popreceipt", &message.receipt)])?;
        let r = self.account.call(Method::DELETE, url, "", Bytes::new()).await?;
        Account::check(&r, &[StatusCode::NOT_FOUND])
    }
}

/// Built from the environment by the services that hold storage credentials.
pub fn from_env() -> Result<(Blobs, Queue)> {
    use crate::config::env;
    let account = Account::new(&env("STORAGE_ACCOUNT")?, &env("STORAGE_KEY")?)?;
    let blobs = Blobs::new(account.clone(), &env("BLOB_URL")?, "files");
    Ok((blobs, Queue::new(account, &env("QUEUE_URL")?, "jobs")))
}

#[cfg(test)]
mod xml {
    use super::*;

    #[test]
    fn a_tag_is_the_text_between_its_markers() {
        let xml = "<Message><Id>a1</Id><Receipt>r&amp;2</Receipt></Message>";
        assert_eq!(tag(xml, "Id"), Some("a1"));
        assert_eq!(tag(xml, "Receipt"), Some("r&amp;2"));
        assert_eq!(tag(xml, "Missing"), None);
        assert_eq!(tag("<Id>unclosed", "Id"), None);
    }
}

#[cfg(test)]
mod clients {
    use super::*;
    use crate::error::Code;
    use crate::testkit::server::{Log, Seen, recording};
    use axum::http::StatusCode as Status;

    const KEY: [u8; 32] = [7; 32];

    /// A store that answers every call with `status` and `body`.
    async fn store(status: Status, body: &'static str) -> (Blobs, Queue, Log) {
        let (at, log) = recording(move |_| (status, body.to_owned())).await;
        let account = Account::new("acct", &BASE64.encode(KEY)).unwrap();
        let base = format!("{at}/acct");
        (Blobs::new(account.clone(), &base, "files"), Queue::new(account, &base, "jobs"), log)
    }

    fn calls(log: &Log) -> Vec<String> {
        log.lock().unwrap().iter().map(|s| format!("{} {}", s.method, s.uri)).collect()
    }

    /// What the file store itself would sign, from what reached it.
    fn signature(seen: &Seen, length: &str, resource: &str) -> String {
        let to_sign = format!(
            "{}\n\n\n{length}\n\n{}\n\n\n\n\n\n\nx-ms-date:{}\nx-ms-version:2021-08-06\n{resource}",
            seen.method,
            seen.header("content-type").unwrap_or_default(),
            seen.header("x-ms-date").unwrap(),
        );
        let mut mac = Hmac::<Sha256>::new_from_slice(&KEY).unwrap();
        mac.update(to_sign.as_bytes());
        format!("SharedKey acct:{}", BASE64.encode(mac.finalize().into_bytes()))
    }

    #[tokio::test]
    async fn a_file_is_uploaded_in_signed_blocks_and_then_committed() {
        let (blobs, _, log) = store(Status::CREATED, "").await;
        blobs.put("a", Bytes::from_static(b"text")).await.unwrap();
        let block = BASE64.encode("00000000");
        let query = block.replace('=', "%3D");
        assert_eq!(
            calls(&log),
            [format!("PUT /acct/files/a?comp=block&blockid={query}"), "PUT /acct/files/a?comp=blocklist".to_owned()]
        );
        let sent = log.lock().unwrap().clone();
        assert_eq!((sent[0].body.as_str(), sent[0].header("content-type")), ("text", Some("application/octet-stream")));
        let resource = format!("/acct/acct/files/a\nblockid:{block}\ncomp:block");
        assert_eq!(sent[0].header("authorization").unwrap(), signature(&sent[0], "4", &resource));
        assert!(sent[1].body.ends_with(&format!("<BlockList><Latest>{block}</Latest></BlockList>")));
    }

    #[tokio::test]
    async fn an_empty_write_states_its_length_and_reads_and_deletes_send_none() {
        let (blobs, queue, log) = store(Status::OK, "kept").await;
        blobs.create_container().await.unwrap();
        assert_eq!(blobs.get("a").await.unwrap().text().await.unwrap(), "kept");
        blobs.delete("a").await.unwrap();
        queue.create().await.unwrap();
        assert_eq!(
            calls(&log),
            ["PUT /acct/files?restype=container", "GET /acct/files/a", "DELETE /acct/files/a", "PUT /acct/jobs"]
        );
        let sent = log.lock().unwrap().clone();
        let lengths: Vec<_> = sent.iter().map(|s| s.header("content-length")).collect();
        assert_eq!(lengths, [Some("0"), None, None, Some("0")]);
        assert_eq!(sent[1].header("content-type"), None);
        assert_eq!(sent[1].header("x-ms-version"), Some("2021-08-06"));
        assert_eq!(sent[1].header("authorization").unwrap(), signature(&sent[1], "", "/acct/acct/files/a"));
    }

    #[tokio::test]
    async fn what_is_already_there_or_already_gone_is_not_an_error_and_other_refusals_are() {
        let (blobs, queue, _) = store(Status::CONFLICT, "").await;
        blobs.create_container().await.unwrap();
        queue.create().await.unwrap();
        assert_eq!(blobs.delete("a").await.unwrap_err().code, Code::Internal);

        let (blobs, queue, _) = store(Status::NOT_FOUND, "").await;
        blobs.delete("a").await.unwrap();
        queue.delete(&Message { id: "1".into(), receipt: "r".into() }).await.unwrap();
        assert_eq!(blobs.get("a").await.err().unwrap().code, Code::NotFound);

        let (blobs, queue, _) = store(Status::INTERNAL_SERVER_ERROR, "").await;
        assert_eq!(blobs.create_container().await.unwrap_err().code, Code::Unavailable);
        assert_eq!(blobs.put_block("a", 0, Bytes::new()).await.unwrap_err().code, Code::Unavailable);
        assert_eq!(blobs.commit("a", 1).await.unwrap_err().code, Code::Unavailable);
        assert_eq!(blobs.get("a").await.err().unwrap().code, Code::Unavailable);
        assert_eq!(queue.create().await.unwrap_err().code, Code::Unavailable);
        assert_eq!(queue.send("x").await.unwrap_err().code, Code::Unavailable);
        assert_eq!(queue.receive(1).await.err().unwrap().code, Code::Unavailable);
    }

    #[tokio::test]
    async fn a_message_is_sent_in_base64_received_hidden_and_deleted_by_its_receipt() {
        let waiting = "<QueueMessage><MessageId>m1</MessageId><PopReceipt>r1</PopReceipt></QueueMessage>";
        let (_, queue, log) = store(Status::OK, waiting).await;
        queue.send("job").await.unwrap();
        let message = queue.receive(30).await.unwrap().unwrap();
        assert_eq!((message.id.as_str(), message.receipt.as_str()), ("m1", "r1"));
        queue.delete(&message).await.unwrap();
        assert_eq!(
            calls(&log),
            [
                "POST /acct/jobs/messages",
                "GET /acct/jobs/messages?visibilitytimeout=30",
                "DELETE /acct/jobs/messages/m1?popreceipt=r1"
            ]
        );
        let text = BASE64.encode("job");
        assert!(log.lock().unwrap()[0].body.contains(&format!("<MessageText>{text}</MessageText>")));

        let (_, empty, _) = store(Status::OK, "<QueueMessagesList />").await;
        assert!(empty.receive(30).await.unwrap().is_none());
    }
}
