//! SOAP 1.1 serialization and loopback adapter. Beta transport lives in its own module.
pub mod beta;

use std::{fmt, net::SocketAddr, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{
    Method, Request, Url,
    header::{CONTENT_TYPE, HeaderValue},
};

use crate::{
    InvoicingProvider, LookupError, LookupRequest, Outcome, PackagedDocument, ProviderKind,
    reply::{self, Operation},
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

const SOAP_NS: &str = "http://schemas.xmlsoap.org/soap/envelope/";
const SERVICE_NS: &str = "http://service.sunat.gob.pe";
const WSSE_NS: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd";
const PASSWORD_TEXT: &str = "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0#PasswordText";

/// Sends each request exactly once, over plain HTTP to a loopback address.
pub struct SoapClient {
    http: reqwest::Client,
    addr: SocketAddr,
    ruc: String,
    username: String,
    password: String,
}

// Manual so that credentials can never reach a log.
impl fmt::Debug for SoapClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SoapClient")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

/// Reasons are static so that they cannot carry request data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    /// No byte of the request left this process.
    NotSent(&'static str),
    Ambiguous(&'static str),
}

impl SoapClient {
    /// `username` is sent verbatim in the WS-Security header.
    pub fn local(
        addr: SocketAddr,
        ruc: String,
        username: String,
        password: String,
    ) -> Result<Self, &'static str> {
        if !addr.ip().is_loopback() || addr.port() == 0 {
            return Err("address must be loopback with a non-zero port");
        }
        if ruc.len() != 11 || !is_digits(&ruc) {
            return Err("RUC must have 11 digits");
        }
        if !is_plain_text(&username) || !is_plain_text(&password) {
            return Err("credentials must be non-empty and free of control characters");
        }
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            // A reused idle connection could be resent transparently.
            .pool_max_idle_per_host(0)
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TOTAL_TIMEOUT)
            .build()
            .map_err(|_| "HTTP client could not be built")?;
        Ok(Self {
            http,
            addr,
            ruc,
            username,
            password,
        })
    }

    /// Sends a summary or voiding file once. Expects `document_id` such as
    /// `RC-20260131-1` and `file_name` equal to `{ruc}-{document_id}.zip`.
    pub async fn send_summary(&self, document: &PackagedDocument) -> Outcome {
        let id = &document.document_id;
        if !(id.starts_with("RC-") || id.starts_with("RA-"))
            || document.file_name != format!("{}-{id}.zip", self.ruc)
        {
            return not_processed("summary identifier or file name is invalid");
        }
        self.send_file(Operation::SendSummary, document).await
    }

    async fn send_file(&self, operation: Operation, document: &PackagedDocument) -> Outcome {
        let content = STANDARD.encode(&document.bytes);
        let fields = file_fields(document, &content);
        match self.call(operation, &fields).await {
            Ok((status, body)) => reply::parse(operation, status, &body, &document.document_id)
                .unwrap_or_else(|error| Outcome::UnknownDelivery {
                    reason: error.reason,
                }),
            Err(Failure::NotSent(reason)) => not_processed(reason),
            Err(Failure::Ambiguous(reason)) => Outcome::UnknownDelivery {
                reason: reason.into(),
            },
        }
    }

    async fn call(
        &self,
        operation: Operation,
        fields: &[(&str, &str)],
    ) -> Result<(u16, Vec<u8>), Failure> {
        let (_, path) = route(operation);
        let url = Url::parse(&format!("http://{}{path}", self.addr))
            .map_err(|_| Failure::NotSent("invalid local service address"))?;
        let request = soap_request(url, &self.username, &self.password, operation, fields);
        let mut response = self.http.execute(request).await.map_err(|error| {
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
}

impl InvoicingProvider for SoapClient {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Sunat
    }

    async fn submit(&self, document: &PackagedDocument) -> Outcome {
        let id = &document.document_id;
        if split_invoice_id(id).is_none()
            || document.file_name != format!("{}-01-{id}.zip", self.ruc)
        {
            return not_processed("invoice identifier or file name is invalid");
        }
        self.send_file(Operation::SendBill, document).await
    }

    async fn lookup(&self, request: &LookupRequest) -> Result<Outcome, LookupError> {
        let (operation, result) = if let Some(ticket) = &request.ticket {
            if !is_plain_text(ticket) {
                return Err(lookup_error("ticket is invalid"));
            }
            let operation = Operation::GetStatus;
            (operation, self.call(operation, &[("ticket", ticket)]).await)
        } else {
            let (series, number) = split_invoice_id(&request.document_id)
                .ok_or_else(|| lookup_error("invoice identifier is invalid"))?;
            let operation = Operation::GetStatusCdr;
            let fields = [
                ("rucComprobante", self.ruc.as_str()),
                ("tipoComprobante", "01"),
                ("serieComprobante", series),
                ("numeroComprobante", number),
            ];
            (operation, self.call(operation, &fields).await)
        };
        let (status, body) = result.map_err(|failure| match failure {
            Failure::NotSent(reason) | Failure::Ambiguous(reason) => lookup_error(reason),
        })?;
        reply::parse(operation, status, &body, &request.document_id)
    }
}

fn route(operation: Operation) -> (&'static str, &'static str) {
    match operation {
        Operation::SendBill => ("sendBill", "/billService"),
        Operation::SendSummary => ("sendSummary", "/billService"),
        Operation::GetStatus => ("getStatus", "/billService"),
        Operation::GetStatusCdr => ("getStatusCdr", "/billConsultService"),
    }
}

fn file_fields<'a>(
    document: &'a PackagedDocument,
    encoded: &'a str,
) -> [(&'static str, &'a str); 2] {
    [
        ("fileName", document.file_name.as_str()),
        ("contentFile", encoded),
    ]
}

// The simulator and the offline beta check use identical SOAP serialization.
fn soap_request(
    url: Url,
    username: &str,
    password: &str,
    operation: Operation,
    fields: &[(&str, &str)],
) -> Request {
    let (method, _) = route(operation);
    let mut request = Request::new(Method::POST, url);
    let headers = request.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/xml; charset=utf-8"),
    );
    headers.insert(
        "soapaction",
        HeaderValue::from_str(&format!("\"urn:{method}\"")).expect("static SOAP action"),
    );
    *request.body_mut() = Some(envelope(username, password, method, fields).into());
    request
}

fn envelope(username: &str, password: &str, method: &str, fields: &[(&str, &str)]) -> String {
    let fields: String = fields
        .iter()
        .map(|(name, value)| format!("<{name}>{}</{name}>", escape(value)))
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <soapenv:Envelope xmlns:soapenv=\"{SOAP_NS}\" xmlns:ser=\"{SERVICE_NS}\" xmlns:wsse=\"{WSSE_NS}\">\
         <soapenv:Header><wsse:Security><wsse:UsernameToken>\
         <wsse:Username>{}</wsse:Username>\
         <wsse:Password Type=\"{PASSWORD_TEXT}\">{}</wsse:Password>\
         </wsse:UsernameToken></wsse:Security></soapenv:Header>\
         <soapenv:Body><ser:{method}>{fields}</ser:{method}></soapenv:Body>\
         </soapenv:Envelope>",
        escape(username),
        escape(password),
    )
}

fn escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// Non-empty and made only of characters XML 1.0 can carry unchanged.
fn is_plain_text(value: &str) -> bool {
    !value.is_empty()
        && !value
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{FFFE}' | '\u{FFFF}'))
}

fn is_digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

/// Splits `F001-1` into series and number.
fn split_invoice_id(id: &str) -> Option<(&str, &str)> {
    let (series, number) = id.split_once('-')?;
    let valid = series.starts_with('F')
        && series.len() == 4
        && !number.starts_with('0')
        && series
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && number.len() <= 8
        && is_digits(number);
    valid.then_some((series, number))
}

fn not_processed(reason: &str) -> Outcome {
    Outcome::NotProcessed {
        reason: reason.into(),
    }
}

fn lookup_error(reason: &str) -> LookupError {
    LookupError {
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread::{self, JoinHandle},
    };

    const RUC: &str = "20123456786";
    const PASSWORD: &str = "p<&>\"'w";

    fn client(addr: SocketAddr) -> SoapClient {
        SoapClient::local(addr, RUC.into(), "user&1".into(), PASSWORD.into()).unwrap()
    }

    fn invoice() -> PackagedDocument {
        PackagedDocument {
            document_id: "F001-1".into(),
            file_name: format!("{RUC}-01-F001-1.zip"),
            bytes: vec![0, 1, 255],
        }
    }

    /// Answers one request with raw bytes, closes, and returns the request.
    fn serve(response: Vec<u8>) -> (SocketAddr, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                assert_ne!(read, 0, "request ended early");
                request.extend_from_slice(&buffer[..read]);
                if request.ends_with(b"</soapenv:Envelope>") {
                    break;
                }
            }
            // The client may hang up early on purpose.
            let _ = stream.write_all(&response);
            String::from_utf8(request).unwrap()
        });
        (addr, server)
    }

    fn http(status: &str, body: &str) -> Vec<u8> {
        format!("HTTP/1.1 {status}\r\nContent-Type: text/xml\r\nConnection: close\r\n\r\n{body}")
            .into_bytes()
    }

    fn body(request: &str) -> &str {
        request.split_once("\r\n\r\n").unwrap().1
    }

    fn assert_call(request: &str, path: &str, method: &str, expected: &[(&str, &str)]) {
        let head = request.split_once("\r\n\r\n").unwrap().0;
        assert!(head.starts_with(&format!("POST {path} HTTP/1.1\r\n")));
        let header = |name: &str| {
            head.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim())
            })
        };
        assert_eq!(header("content-type"), Some("text/xml; charset=utf-8"));
        assert_eq!(
            header("soapaction"),
            Some(format!("\"urn:{method}\"").as_str())
        );

        let document = roxmltree::Document::parse(body(request)).unwrap();
        let call = document
            .descendants()
            .find(|node| node.has_tag_name((SERVICE_NS, method)))
            .unwrap();
        assert!(call.parent().unwrap().has_tag_name((SOAP_NS, "Body")));
        let fields: Vec<_> = call
            .children()
            .map(|node| {
                assert_eq!(node.tag_name().namespace(), None);
                (node.tag_name().name(), node.text().unwrap_or_default())
            })
            .collect();
        assert_eq!(fields, expected);
    }

    #[test]
    fn envelope_escapes_values_and_uses_standard_namespaces() {
        let xml = envelope("user&1", PASSWORD, "getStatus", &[("ticket", "<1>")]);
        let document = roxmltree::Document::parse(&xml).unwrap();
        let find = |namespace: &str, name: &str| {
            document
                .descendants()
                .find(|node| {
                    node.tag_name().namespace() == Some(namespace) && node.tag_name().name() == name
                })
                .unwrap()
        };
        assert!(document.root_element().has_tag_name((SOAP_NS, "Envelope")));
        let token = find(WSSE_NS, "UsernameToken");
        assert!(token.parent().unwrap().has_tag_name((WSSE_NS, "Security")));
        assert_eq!(find(WSSE_NS, "Username").text(), Some("user&1"));
        let password = find(WSSE_NS, "Password");
        assert_eq!(password.text(), Some(PASSWORD));
        assert_eq!(password.attribute("Type"), Some(PASSWORD_TEXT));
        let call = find(SERVICE_NS, "getStatus");
        assert_eq!(call.first_element_child().unwrap().text(), Some("<1>"));
    }

    #[test]
    fn constructor_accepts_only_loopback_and_valid_values() {
        let build = |addr: &str, ruc: &str, password: &str| {
            SoapClient::local(
                addr.parse().unwrap(),
                ruc.into(),
                "user".into(),
                password.into(),
            )
        };
        assert!(build("127.0.0.1:80", RUC, "x").is_ok());
        assert!(build("[::1]:80", RUC, "x").is_ok());
        for addr in ["192.0.2.1:80", "0.0.0.0:80", "127.0.0.1:0"] {
            assert!(build(addr, RUC, "x").is_err());
        }
        assert!(build("127.0.0.1:80", "123", "x").is_err());
        assert!(build("127.0.0.1:80", RUC, "").is_err());
        assert!(build("127.0.0.1:80", RUC, "a\0b").is_err());
    }

    #[test]
    fn debug_hides_credentials() {
        let debug = format!("{:?}", client("127.0.0.1:80".parse().unwrap()));
        assert!(!debug.contains("user&1"));
        assert!(!debug.contains("p<&>"));
    }

    #[tokio::test]
    async fn submit_sends_one_send_bill_and_treats_a_lost_reply_as_unknown() {
        let (addr, server) = serve(Vec::new());
        let outcome = client(addr).submit(&invoice()).await;
        assert!(matches!(outcome, Outcome::UnknownDelivery { .. }));
        assert_call(
            &server.join().unwrap(),
            "/billService",
            "sendBill",
            &[
                ("fileName", "20123456786-01-F001-1.zip"),
                ("contentFile", "AAH/"),
            ],
        );
    }

    #[tokio::test]
    async fn oversized_and_unparseable_replies_are_unknown() {
        for text in ["x".repeat(MAX_BODY_BYTES + 1), "not xml".into()] {
            let (addr, server) = serve(http("200 OK", &text));
            let outcome = client(addr).submit(&invoice()).await;
            assert!(matches!(outcome, Outcome::UnknownDelivery { .. }));
            server.join().unwrap();
        }
    }

    #[tokio::test]
    async fn refused_connections_and_invalid_documents_are_not_processed() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let client = client(addr);
        let mut renamed = invoice();
        renamed.file_name = "other.zip".into();
        for outcome in [
            client.submit(&invoice()).await,
            client.submit(&renamed).await,
            client.send_summary(&invoice()).await,
        ] {
            assert!(matches!(outcome, Outcome::NotProcessed { .. }));
        }
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        target.set_nonblocking(true).unwrap();
        let location = target.local_addr().unwrap();
        let (addr, server) = serve(
            format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{location}/\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .into_bytes(),
        );
        client(addr).submit(&invoice()).await;
        server.join().unwrap();
        assert_eq!(
            target.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[tokio::test]
    async fn summary_returns_the_ticket() {
        let (addr, server) = serve(http(
            "200 OK",
            &format!(
                "<s:Envelope xmlns:s=\"{SOAP_NS}\"><s:Body>\
                 <r:sendSummaryResponse xmlns:r=\"{SERVICE_NS}\"><ticket>123</ticket>\
                 </r:sendSummaryResponse></s:Body></s:Envelope>"
            ),
        ));
        let summary = PackagedDocument {
            document_id: "RC-20260131-1".into(),
            file_name: format!("{RUC}-RC-20260131-1.zip"),
            bytes: vec![0],
        };
        assert_eq!(
            client(addr).send_summary(&summary).await,
            Outcome::Pending {
                ticket: "123".into()
            }
        );
        assert_call(
            &server.join().unwrap(),
            "/billService",
            "sendSummary",
            &[
                ("fileName", "20123456786-RC-20260131-1.zip"),
                ("contentFile", "AA=="),
            ],
        );
    }

    #[tokio::test]
    async fn lookup_chooses_the_method_from_the_ticket() {
        let cdr_fields = [
            ("rucComprobante", RUC),
            ("tipoComprobante", "01"),
            ("serieComprobante", "F001"),
            ("numeroComprobante", "1"),
        ];
        let cases = [
            (
                Some("123"),
                "/billService",
                "getStatus",
                &[("ticket", "123")][..],
            ),
            (None, "/billConsultService", "getStatusCdr", &cdr_fields[..]),
        ];
        for (ticket, path, method, fields) in cases {
            let (addr, server) = serve(Vec::new());
            let request = LookupRequest {
                document_id: "F001-1".into(),
                ticket: ticket.map(Into::into),
            };
            assert!(client(addr).lookup(&request).await.is_err());
            assert_call(&server.join().unwrap(), path, method, fields);
        }
    }

    #[test]
    fn invoice_identifiers_are_validated() {
        assert_eq!(split_invoice_id("F001-1"), Some(("F001", "1")));
        for id in [
            "F001",
            "F001-",
            "f001-1",
            "B001-1",
            "F001-0",
            "F001-01",
            "F01-1",
            "F001-123456789",
            "F001-1-2",
        ] {
            assert_eq!(split_invoice_id(id), None);
        }
    }
}
