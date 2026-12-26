//! A private loopback SOAP service for synthetic invoices. No external endpoint is configurable.
use base64::{Engine, engine::general_purpose::STANDARD};
use invoicing_provider::SoapClient;
use invoicing_signing::{Certificate, SimulationIdentity};
use laravel::axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use roxmltree::Node;
use serde_json::Value;
use sqlx::PgPool;
use std::{
    io::{Cursor, Write},
    sync::Arc,
};
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;
use zip::{ZipWriter, write::SimpleFileOptions};

const SOAP: &str = "http://schemas.xmlsoap.org/soap/envelope/";
const SERVICE: &str = "http://service.sunat.gob.pe";
const WSSE: &str =
    "http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd";

#[derive(Clone, Copy, PartialEq)]
pub enum Scenario {
    Accept,
    Observe,
    Reject,
    LostReply,
    FaultOnce,
}

impl std::str::FromStr for Scenario {
    type Err = &'static str;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "accept" => Ok(Self::Accept),
            "observe" => Ok(Self::Observe),
            "reject" => Ok(Self::Reject),
            "lost_reply" => Ok(Self::LostReply),
            "fault_once" => Ok(Self::FaultOnce),
            _ => Err("invalid SIMULATION_SCENARIO"),
        }
    }
}

pub(super) struct Simulation {
    pub issuer: Value,
    pub certificate: Arc<Certificate>,
    pub client: SoapClient,
    server: JoinHandle<()>,
}

impl Drop for Simulation {
    fn drop(&mut self) {
        self.server.abort();
    }
}

struct Mock {
    db: PgPool,
    scenario: Scenario,
    ruc: String,
    password: String,
}

impl Simulation {
    pub async fn start(db: PgPool, scenario: Scenario) -> Result<Self, sqlx::Error> {
        let certificate = tokio::task::spawn_blocking(|| {
            SimulationIdentity::generate().and_then(|id| Ok(id.certificate()?))
        })
        .await
        .map_err(|e| sqlx::Error::Configuration(Box::new(e)))?
        .map_err(sqlx::Error::Configuration)?;
        let fixture: Value = serde_json::from_str(include_str!("../../../examples/invoice.json"))
            .map_err(|e| sqlx::Error::Configuration(Box::new(e)))?;
        let issuer = fixture["issuer"].clone();
        let ruc = issuer["ruc"]
            .as_str()
            .expect("fixture issuer RUC")
            .to_owned();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let password = Uuid::new_v4().to_string();
        let client = SoapClient::local(
            listener.local_addr()?,
            ruc.clone(),
            format!("{ruc}TEST"),
            password.clone(),
        )
        .map_err(|e| sqlx::Error::Configuration(e.into()))?;
        let service = Router::new()
            .route("/billService", post(send))
            .route("/billConsultService", post(lookup))
            .with_state(Arc::new(Mock {
                db,
                scenario,
                ruc,
                password,
            }));
        let server = tokio::spawn(async move {
            let _ = laravel::axum::serve(listener, service).await;
        });
        Ok(Self {
            issuer,
            certificate: Arc::new(certificate),
            client,
            server,
        })
    }
}

fn child<'a>(node: Node<'a, '_>, namespace: &str, name: &str) -> Option<Node<'a, 'a>> {
    node.children().find(|n| n.has_tag_name((namespace, name)))
}

fn field<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.children().find(|n| n.has_tag_name(name))?.text()
}

fn request<'a>(
    mock: &Mock,
    headers: &HeaderMap,
    doc: &'a roxmltree::Document<'_>,
    action: &str,
) -> Option<Node<'a, 'a>> {
    let root = doc.root_element();
    if !root.has_tag_name((SOAP, "Envelope"))
        || headers.get("soapaction")?.to_str().ok()?.trim_matches('"') != format!("urn:{action}")
    {
        return None;
    }
    let security = child(child(root, SOAP, "Header")?, WSSE, "Security")?;
    let token = child(security, WSSE, "UsernameToken")?;
    if child(token, WSSE, "Username")?.text()? != format!("{}TEST", mock.ruc)
        || child(token, WSSE, "Password")?.text()? != mock.password
    {
        return None;
    }
    child(child(root, SOAP, "Body")?, SERVICE, action)
}

fn envelope(status: StatusCode, body: &str) -> Response {
    let xml = format!(
        r#"<s:Envelope xmlns:s="{SOAP}" xmlns:m="{SERVICE}"><s:Body>{body}</s:Body></s:Envelope>"#
    );
    (status, [("content-type", "text/xml; charset=utf-8")], xml).into_response()
}

fn fault() -> Response {
    envelope(
        StatusCode::INTERNAL_SERVER_ERROR,
        "<s:Fault><faultcode>s:Client.0111</faultcode><faultstring>Simulated permission fault</faultstring></s:Fault>",
    )
}

fn make_cdr(
    stem: &str,
    document: &str,
    date: &str,
    ruc: &str,
    scenario: Scenario,
) -> zip::result::ZipResult<Vec<u8>> {
    let (code, description) = if scenario == Scenario::Reject {
        ("2335", "Simulated rejection")
    } else {
        ("0", "Simulated acceptance")
    };
    let note = if scenario == Scenario::Observe {
        "<b:Note>4252 - Simulated observation</b:Note>"
    } else {
        ""
    };
    let mut archive = ZipWriter::new(Cursor::new(Vec::new()));
    archive.start_file(format!("R-{stem}.xml"), SimpleFileOptions::default())?;
    write!(
        archive,
        r#"<ApplicationResponse xmlns="urn:oasis:names:specification:ubl:schema:xsd:ApplicationResponse-2"
      xmlns:a="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2"
      xmlns:b="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
      <b:UBLVersionID>2.1</b:UBLVersionID>
      <b:ID>SIMULATION-{document}</b:ID>
      <b:IssueDate>{date}</b:IssueDate>{note}
      <a:SenderParty><a:PartyName><b:Name>Local SOAP simulator</b:Name></a:PartyName></a:SenderParty>
      <a:ReceiverParty><a:PartyIdentification><b:ID>{ruc}</b:ID></a:PartyIdentification></a:ReceiverParty>
      <a:DocumentResponse><a:Response><b:ReferenceID>{document}</b:ReferenceID>
      <b:ResponseCode>{code}</b:ResponseCode><b:Description>{description}</b:Description></a:Response>
      <a:DocumentReference><b:ID>{document}</b:ID></a:DocumentReference></a:DocumentResponse></ApplicationResponse>"#
    )?;
    Ok(archive.finish()?.into_inner())
}

async fn send(
    State(mock): State<Arc<Mock>>,
    headers: HeaderMap,
    body: String,
) -> Result<Response, StatusCode> {
    let doc = roxmltree::Document::parse(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let Some(operation) = request(&mock, &headers, &doc, "sendBill") else {
        return Ok(fault());
    };
    let name = field(operation, "fileName")
        .and_then(|s| s.strip_suffix(".zip"))
        .ok_or(StatusCode::BAD_REQUEST)?;
    let content = STANDARD
        .decode(field(operation, "contentFile").ok_or(StatusCode::BAD_REQUEST)?)
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    // Match the exact committed submission. The simulator cannot decide an unclaimed invoice.
    let (document, attempt, date): (String, i32, String) = sqlx::query_as(
        "SELECT document_id, attempt, request->>'issue_date'
         FROM invoices WHERE stem=$1 AND zip=$2 AND status='submitting'",
    )
    .bind(name)
    .bind(content)
    .fetch_one(&mock.db)
    .await
    .map_err(|_| StatusCode::BAD_REQUEST)?;
    if mock.scenario == Scenario::FaultOnce && attempt == 1 {
        return Ok(fault());
    }
    let cdr = make_cdr(name, &document, &date, &mock.ruc, mock.scenario)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let saved: Vec<u8> = sqlx::query_scalar(
        "INSERT INTO simulated_receipts(document_id,cdr) VALUES ($1,$2)
         ON CONFLICT (document_id) DO UPDATE SET submissions=simulated_receipts.submissions+1
         RETURNING cdr",
    )
    .bind(document)
    .bind(cdr)
    .fetch_one(&mock.db)
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if mock.scenario == Scenario::LostReply {
        // Simulate an upstream gateway losing the response after the provider committed it.
        return Err(StatusCode::BAD_GATEWAY);
    }
    Ok(envelope(
        StatusCode::OK,
        &format!(
            "<m:sendBillResponse><applicationResponse>{}</applicationResponse></m:sendBillResponse>",
            STANDARD.encode(saved)
        ),
    ))
}

async fn lookup(
    State(mock): State<Arc<Mock>>,
    headers: HeaderMap,
    body: String,
) -> Result<Response, StatusCode> {
    let doc = roxmltree::Document::parse(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let Some(operation) = request(&mock, &headers, &doc, "getStatusCdr") else {
        return Ok(fault());
    };
    if field(operation, "rucComprobante") != Some(&mock.ruc)
        || field(operation, "tipoComprobante") != Some("01")
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let series = field(operation, "serieComprobante").ok_or(StatusCode::BAD_REQUEST)?;
    let number = field(operation, "numeroComprobante").ok_or(StatusCode::BAD_REQUEST)?;
    let cdr: Vec<u8> = sqlx::query_scalar(
        "UPDATE simulated_receipts SET lookups=lookups+1 WHERE document_id=$1 RETURNING cdr",
    )
    .bind(format!("{series}-{number}"))
    .fetch_one(&mock.db)
    .await
    .map_err(|_| StatusCode::NOT_FOUND)?;
    Ok(envelope(
        StatusCode::OK,
        &format!(
            "<m:getStatusCdrResponse><statusCdr><statusCode>0001</statusCode><content>{}</content></statusCdr></m:getStatusCdrResponse>",
            STANDARD.encode(cdr)
        ),
    ))
}
