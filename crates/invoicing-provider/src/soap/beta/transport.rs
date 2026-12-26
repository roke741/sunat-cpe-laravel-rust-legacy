//! Single-attempt HTTPS delivery of a prepared bill to the SUNAT beta service.

use std::time::Duration;

use reqwest::{Client, ClientBuilder, Request};

use super::super::{Failure, MAX_BODY_BYTES, not_processed};
use super::{ENDPOINT, PreparedBill};
use crate::{
    Outcome,
    reply::{self, Operation},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Covers the whole exchange, from connecting to reading the last body byte.
const TOTAL_TIMEOUT: Duration = Duration::from_secs(35);

/// The body is untrusted diagnostic evidence. Never print it or feed it to a browser.
pub struct BetaResponse {
    pub outcome: Outcome,
    pub http: Option<(u16, Vec<u8>)>,
}

impl BetaResponse {
    fn failed(outcome: Outcome) -> Self {
        Self {
            outcome,
            http: None,
        }
    }
}

impl PreparedBill {
    /// Sends once to beta. There is no fallback to a production consultation service.
    pub async fn submit_once(self) -> BetaResponse {
        if self.request.url().as_str() != ENDPOINT {
            return BetaResponse::failed(not_processed("the request is not for the beta endpoint"));
        }
        if !self.demo {
            return BetaResponse::failed(not_processed("only the public demo account is allowed"));
        }
        match https_client() {
            Ok(client) => deliver(&client, self.request, &self.document_id).await,
            Err(reason) => BetaResponse::failed(not_processed(reason)),
        }
    }
}

/// A public GET with no SOAP body, authentication, document or issuer information.
pub async fn check_service() -> Result<(), &'static str> {
    let url = reqwest::Url::parse(&format!("{ENDPOINT}?wsdl")).map_err(|_| "invalid WSDL URL")?;
    let (status, bytes) = exchange(&https_client()?, Request::new(reqwest::Method::GET, url))
        .await
        .map_err(|_| "could not retrieve the public WSDL over HTTPS")?;
    if status != 200 || !matches_binding(&bytes) {
        return Err("unexpected beta WSDL or status");
    }
    Ok(())
}

fn matches_binding(bytes: &[u8]) -> bool {
    const WSDL: &str = "http://schemas.xmlsoap.org/wsdl/";
    const SOAP: &str = "http://schemas.xmlsoap.org/wsdl/soap/";
    let Ok(xml) = std::str::from_utf8(bytes) else {
        return false;
    };
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return false;
    };
    let action = doc.descendants().any(|op| {
        op.has_tag_name((WSDL, "operation"))
            && op.attribute("name") == Some("sendBill")
            && op.children().any(|n| {
                n.has_tag_name((SOAP, "operation"))
                    && n.attribute("soapAction") == Some("urn:sendBill")
            })
    });
    action
        && doc.descendants().any(|n| {
            n.has_tag_name((SOAP, "address"))
                && n.attribute("location")
                    .and_then(|loc| reqwest::Url::parse(loc).ok())
                    .is_some_and(|url| url.as_str() == ENDPOINT)
        })
}

fn https_client() -> Result<Client, &'static str> {
    client_builder()
        .https_only(true)
        .build()
        .map_err(|_| "HTTP client could not be built")
}

/// Every setting except the HTTPS requirement, which loopback tests cannot meet.
fn client_builder() -> ClientBuilder {
    Client::builder()
        .tls_backend_rustls()
        .http1_only()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        // A reused idle connection could be resent transparently.
        .pool_max_idle_per_host(0)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(TOTAL_TIMEOUT)
}

async fn deliver(client: &Client, request: Request, document_id: &str) -> BetaResponse {
    match exchange(client, request).await {
        Ok((status, body)) => {
            let outcome = reply::parse(Operation::SendBill, status, &body, document_id)
                .unwrap_or_else(|error| Outcome::UnknownDelivery {
                    reason: error.reason,
                });
            BetaResponse {
                outcome,
                http: Some((status, body)),
            }
        }
        Err(Failure::NotSent(reason)) => BetaResponse::failed(not_processed(reason)),
        Err(Failure::Ambiguous(reason)) => BetaResponse::failed(Outcome::UnknownDelivery {
            reason: reason.into(),
        }),
    }
}

/// Transport errors are replaced by static reasons, never quoted.
async fn exchange(client: &Client, request: Request) -> Result<(u16, Vec<u8>), Failure> {
    let mut response = client.execute(request).await.map_err(|error| {
        // Connecting includes the TLS handshake, which precedes the request.
        if error.is_connect() || error.is_builder() {
            Failure::NotSent("connection could not be established")
        } else if error.is_timeout() {
            Failure::Ambiguous("timed out waiting for the response")
        } else {
            Failure::Ambiguous("connection failed before a response arrived")
        }
    })?;

    let status = response.status().as_u16();
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| Failure::Ambiguous("response body could not be read"))?
    {
        if chunk.len() > MAX_BODY_BYTES - body.len() {
            return Err(Failure::Ambiguous("response body is too large"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok((status, body))
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Cursor, ErrorKind, Read, Write},
        net::{SocketAddr, TcpListener},
        thread::{self, JoinHandle},
    };

    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use reqwest::{Body, Url};

    use super::super::super::{SERVICE_NS, SOAP_NS};
    use super::super::prepare;
    use super::*;
    use crate::PackagedDocument;

    const RUC: &str = "20123456786";
    const PASSWORD: &str = "synthetic-password";
    const PATH: &str = "/ol-ti-itcpfegem-beta/billService";

    /// A bill whose request is redirected to a loopback server.
    fn bill_for(addr: SocketAddr) -> PreparedBill {
        let document = PackagedDocument {
            document_id: "F001-1".into(),
            file_name: format!("{RUC}-01-F001-1.zip"),
            bytes: vec![0, 1, 255],
        };
        let mut bill = prepare(RUC, &format!("{RUC}USER"), PASSWORD, &document).unwrap();
        *bill.request.url_mut() = Url::parse(&format!("http://{addr}{PATH}")).unwrap();
        bill
    }

    async fn deliver_to(addr: SocketAddr) -> Outcome {
        let bill = bill_for(addr);
        let client = client_builder().build().unwrap();
        deliver(&client, bill.request, &bill.document_id)
            .await
            .outcome
    }

    #[test]
    fn binding_requires_the_correct_action_and_url() {
        let wsdl = format!(
            r#"<w:definitions xmlns:w="http://schemas.xmlsoap.org/wsdl/" xmlns:s="http://schemas.xmlsoap.org/wsdl/soap/"><w:operation name="sendBill"><s:operation soapAction="urn:sendBill"/></w:operation><s:address location="{ENDPOINT}"/></w:definitions>"#
        );
        assert!(matches_binding(wsdl.as_bytes()));
        assert!(!matches_binding(
            wsdl.replace("urn:sendBill", "urn:other").as_bytes()
        ));
        assert!(!matches_binding(
            wsdl.replace("e-beta.", "other.").as_bytes()
        ));
    }

    fn listen() -> (TcpListener, SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        (listener, addr)
    }

    fn assert_no_connection(listener: &TcpListener) {
        listener.set_nonblocking(true).unwrap();
        assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
    }

    /// Answers one request with raw bytes and closes. Returns the request, and
    /// the listener so that further connections can be detected.
    fn serve(response: Vec<u8>) -> (SocketAddr, JoinHandle<(TcpListener, String)>) {
        let (listener, addr) = listen();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            while !request.ends_with(b"</soapenv:Envelope>") {
                let read = stream.read(&mut buffer).unwrap();
                assert_ne!(read, 0, "request ended early");
                request.extend_from_slice(&buffer[..read]);
            }
            // The client may hang up early on purpose.
            let _ = stream.write_all(&response);
            (listener, String::from_utf8(request).unwrap())
        });
        (addr, server)
    }

    /// Delivers to a server giving `response`, checking there is one attempt.
    async fn outcome_of(response: Vec<u8>) -> Outcome {
        let (addr, server) = serve(response);
        let outcome = deliver_to(addr).await;
        let (listener, _) = server.join().unwrap();
        assert_no_connection(&listener);
        outcome
    }

    fn http(status: &str, body: &str) -> Vec<u8> {
        format!("HTTP/1.1 {status}\r\nContent-Type: text/xml\r\nConnection: close\r\n\r\n{body}")
            .into_bytes()
    }

    fn envelope(payload: &str) -> String {
        format!("<s:Envelope xmlns:s=\"{SOAP_NS}\"><s:Body>{payload}</s:Body></s:Envelope>")
    }

    fn cdr(reference: &str, code: &str) -> Vec<u8> {
        const UBL: &str = "urn:oasis:names:specification:ubl:schema:xsd";
        let xml = format!(
            r#"<ApplicationResponse xmlns="{UBL}:ApplicationResponse-2" xmlns:a="{UBL}:CommonAggregateComponents-2" xmlns:c="{UBL}:CommonBasicComponents-2"><a:DocumentResponse><a:Response><c:ReferenceID>{reference}</c:ReferenceID><c:ResponseCode>{code}</c:ResponseCode><c:Description>desc</c:Description></a:Response></a:DocumentResponse></ApplicationResponse>"#
        );
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        archive
            .start_file("R.xml", zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(xml.as_bytes()).unwrap();
        archive.finish().unwrap().into_inner()
    }

    fn bill_reply(cdr: &[u8]) -> String {
        envelope(&format!(
            "<r:sendBillResponse xmlns:r=\"{SERVICE_NS}\"><applicationResponse>{}\
             </applicationResponse></r:sendBillResponse>",
            STANDARD.encode(cdr)
        ))
    }

    fn unknown(reason: &str) -> Outcome {
        Outcome::UnknownDelivery {
            reason: reason.into(),
        }
    }

    #[tokio::test]
    async fn sends_the_prepared_request_once_over_http1() {
        let cdr = cdr("F001-1", "0");
        let (addr, server) = serve(http("200 OK", &bill_reply(&cdr)));
        let bill = bill_for(addr);
        let sent = bill.request.body().and_then(Body::as_bytes).unwrap();
        let expected = String::from_utf8(sent.to_vec()).unwrap();

        assert_eq!(
            deliver_to(addr).await,
            Outcome::Accepted {
                observations: vec![],
                cdr,
            }
        );

        let (listener, request) = server.join().unwrap();
        assert_no_connection(&listener);
        let (head, body) = request.split_once("\r\n\r\n").unwrap();
        assert_eq!(body, expected);
        assert!(head.starts_with(&format!("POST {PATH} HTTP/1.1\r\n")));
        let header = |name: &str| {
            head.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim())
            })
        };
        assert_eq!(header("content-type"), Some("text/xml; charset=utf-8"));
        assert_eq!(header("soapaction"), Some("\"urn:sendBill\""));
        assert_eq!(
            header("content-length"),
            Some(expected.len().to_string().as_str())
        );
    }

    #[tokio::test]
    async fn only_a_cdr_about_this_document_is_final() {
        assert!(matches!(
            outcome_of(http("200 OK", &bill_reply(&cdr("F001-1", "2335")))).await,
            Outcome::Rejected { .. }
        ));
        assert_eq!(
            outcome_of(http("200 OK", &bill_reply(&cdr("F001-2", "0")))).await,
            unknown("the CDR is about another document")
        );
    }

    #[tokio::test]
    async fn faults_are_classified_without_quoting_them() {
        let fault = |code: &str| {
            let payload = format!(
                "<s:Fault><faultcode>s:Client.{code}</faultcode>\
                 <faultstring>{PASSWORD}</faultstring></s:Fault>"
            );
            http("500 Internal Server Error", &envelope(&payload))
        };
        let refused = outcome_of(fault("0111")).await;
        assert!(matches!(refused, Outcome::NotProcessed { .. }));
        assert!(!format!("{refused:?}").contains(PASSWORD));
        assert_eq!(outcome_of(fault("1033")).await, unknown("SOAP fault 1033"));
    }

    #[tokio::test]
    async fn unusable_replies_are_unknown_and_not_retried() {
        assert_eq!(
            outcome_of(Vec::new()).await,
            unknown("connection failed before a response arrived")
        );
        assert_eq!(
            outcome_of(http("503 Service Unavailable", PASSWORD)).await,
            unknown("unexpected HTTP status 503")
        );
        assert_eq!(
            outcome_of(http("200 OK", PASSWORD)).await,
            unknown("the reply is not acceptable XML")
        );
    }

    #[tokio::test]
    async fn a_truncated_body_is_unknown_even_if_it_looks_complete() {
        let body = bill_reply(&cdr("F001-1", "0"));
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len() + 1
        );
        assert_eq!(
            outcome_of(response.into_bytes()).await,
            unknown("response body could not be read")
        );
    }

    #[tokio::test]
    async fn body_limit_is_exact() {
        let mut body = bill_reply(&cdr("F001-1", "0"));
        body.push_str(&" ".repeat(MAX_BODY_BYTES - body.len()));
        assert!(matches!(
            outcome_of(http("200 OK", &body)).await,
            Outcome::Accepted { .. }
        ));
        body.push(' ');
        assert_eq!(
            outcome_of(http("200 OK", &body)).await,
            unknown("response body is too large")
        );
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let (target, location) = listen();
        let response = format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{location}/\r\n\
             Content-Length: 0\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(
            outcome_of(response.into_bytes()).await,
            unknown("unexpected HTTP status 307")
        );
        assert_no_connection(&target);
    }

    #[tokio::test]
    async fn a_timeout_after_connecting_is_unknown_and_not_retried() {
        // The system completes the connection, but nobody ever answers.
        let (listener, addr) = listen();
        let bill = bill_for(addr);
        let client = client_builder()
            .timeout(Duration::from_millis(300))
            .build()
            .unwrap();
        assert_eq!(
            deliver(&client, bill.request, &bill.document_id)
                .await
                .outcome,
            unknown("timed out waiting for the response")
        );
        listener.accept().unwrap();
        assert_no_connection(&listener);
    }

    #[tokio::test]
    async fn a_refused_connection_is_not_processed() {
        let (listener, addr) = listen();
        drop(listener);
        assert_eq!(
            deliver_to(addr).await,
            not_processed("connection could not be established")
        );
    }

    #[tokio::test]
    async fn plain_http_and_other_endpoints_are_refused_before_connecting() {
        let (listener, addr) = listen();
        assert_eq!(
            bill_for(addr).submit_once().await.outcome,
            not_processed("the request is not for the beta endpoint")
        );

        let bill = bill_for(addr);
        let client = https_client().unwrap();
        assert!(matches!(
            deliver(&client, bill.request, &bill.document_id)
                .await
                .outcome,
            Outcome::NotProcessed { .. }
        ));
        assert_no_connection(&listener);
    }
}
