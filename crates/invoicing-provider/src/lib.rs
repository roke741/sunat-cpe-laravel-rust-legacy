//! Provider-neutral delivery, local simulation and optional SUNAT beta transport.
mod reply;
mod soap;
pub use soap::{SoapClient, beta};

use serde::{Deserialize, Serialize};

/// The kind of endpoint an adapter talks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Sunat,
    Ose,
}

/// A document that is already packaged and ready to be sent as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackagedDocument {
    /// Caller-defined identifier, stable across attempts.
    pub document_id: String,
    pub file_name: String,
    pub bytes: Vec<u8>,
}

/// Identifies a previously submitted document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookupRequest {
    pub document_id: String,
    /// Ticket from an earlier [`Outcome::Pending`], when there is one.
    pub ticket: Option<String>,
}

/// A coded message returned by the provider, kept verbatim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderMessage {
    pub code: String,
    pub message: String,
}

/// What is known about a document after a submission or a lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Final. `observations` is empty when the provider reported none.
    Accepted {
        observations: Vec<ProviderMessage>,
        cdr: Vec<u8>,
    },
    /// Final.
    Rejected {
        reasons: Vec<ProviderMessage>,
        cdr: Vec<u8>,
    },
    /// The provider received the document but has not decided yet.
    Pending { ticket: String },
    /// The document was definitely not processed, so resending it is safe.
    NotProcessed { reason: String },
    /// The document may or may not have been received. Requires a lookup.
    UnknownDelivery { reason: String },
}

impl Outcome {
    /// Whether this is a decision that must never be replaced.
    pub fn is_final(&self) -> bool {
        matches!(self, Self::Accepted { .. } | Self::Rejected { .. })
    }
}

/// The lookup itself failed, so nothing new was learned about the document.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("outcome lookup failed: {reason}")]
pub struct LookupError {
    pub reason: String,
}

/// Contract for a provider adapter.
pub trait InvoicingProvider: Send + Sync {
    fn kind(&self) -> ProviderKind;

    /// Submits the document once, without internal retries.
    ///
    /// There is no error channel on purpose: every failure must be classified.
    /// Use [`Outcome::NotProcessed`] only when that is certain, and
    /// [`Outcome::UnknownDelivery`] for anything ambiguous, such as a timeout
    /// after sending started.
    fn submit(&self, document: &PackagedDocument) -> impl Future<Output = Outcome> + Send;

    /// Asks for the outcome of an earlier submission without resending it.
    fn lookup(
        &self,
        request: &LookupRequest,
    ) -> impl Future<Output = Result<Outcome, LookupError>> + Send;
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DeliveryStatus {
    #[default]
    Ready,
    /// An attempt was started and its outcome is not recorded yet. If the
    /// process stops here, record [`Outcome::UnknownDelivery`] on recovery.
    Submitting,
    Observed(Outcome),
}

/// Delivery state of a single document.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Delivery {
    /// Number of the latest attempt; zero before the first one.
    pub attempt: u32,
    pub status: DeliveryStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeliveryEvent {
    /// Must be applied and persisted before calling the provider's `submit`.
    SubmitRequested,
    /// An outcome from `submit` or `lookup`, tagged with the attempt that was
    /// current when that call was made.
    OutcomeReceived { attempt: u32, outcome: Outcome },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransitionError {
    #[error("the submission attempt counter is exhausted")]
    AttemptsExhausted,
    #[error("the document already has a final decision")]
    AlreadyDecided,
    #[error("a submission is already in progress or pending")]
    AwaitingOutcome,
    #[error("delivery is unknown; look up the outcome before resending")]
    LookupRequired,
    #[error("outcome belongs to attempt {received}, but the current attempt is {current}")]
    AttemptMismatch { received: u32, current: u32 },
    #[error("the attempt already has a different pending ticket")]
    TicketMismatch,
}

/// Computes the next delivery state, leaving `current` untouched on error.
///
/// - A final decision is never replaced; receiving the same one again is a no-op.
/// - Submitting is allowed only from `Ready` or after `NotProcessed`.
/// - A final decision is accepted from any started attempt, because it settles
///   the document. Other outcomes count only for the current attempt.
///
/// This is a pure function: callers must serialize the read, transition and
/// write for a document to prevent concurrent submissions.
pub fn transition(current: &Delivery, event: DeliveryEvent) -> Result<Delivery, TransitionError> {
    use DeliveryStatus::{Observed, Ready, Submitting};

    match event {
        DeliveryEvent::SubmitRequested => match &current.status {
            Ready | Observed(Outcome::NotProcessed { .. }) => Ok(Delivery {
                attempt: current
                    .attempt
                    .checked_add(1)
                    .ok_or(TransitionError::AttemptsExhausted)?,
                status: Submitting,
            }),
            Submitting | Observed(Outcome::Pending { .. }) => Err(TransitionError::AwaitingOutcome),
            Observed(Outcome::UnknownDelivery { .. }) => Err(TransitionError::LookupRequired),
            Observed(Outcome::Accepted { .. } | Outcome::Rejected { .. }) => {
                Err(TransitionError::AlreadyDecided)
            }
        },
        DeliveryEvent::OutcomeReceived { attempt, outcome } => {
            if let Observed(decided) = &current.status
                && decided.is_final()
            {
                return if *decided == outcome {
                    Ok(current.clone())
                } else {
                    Err(TransitionError::AlreadyDecided)
                };
            }

            let started = (1..=current.attempt).contains(&attempt);
            if !started || (attempt != current.attempt && !outcome.is_final()) {
                return Err(TransitionError::AttemptMismatch {
                    received: attempt,
                    current: current.attempt,
                });
            }

            if let Observed(Outcome::Pending { ticket }) = &current.status {
                match &outcome {
                    // The ticket is stronger evidence than an unclear result.
                    Outcome::UnknownDelivery { .. } => return Ok(current.clone()),
                    Outcome::Pending { ticket: received } if received != ticket => {
                        return Err(TransitionError::TicketMismatch);
                    }
                    _ => {}
                }
            }

            Ok(Delivery {
                attempt: current.attempt,
                status: Observed(outcome),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::{
        IntoDeserializer,
        value::{Error as ValueError, StrDeserializer},
    };
    use std::{
        fmt,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    fn accepted() -> Outcome {
        Outcome::Accepted {
            observations: vec![],
            cdr: vec![1, 2, 3],
        }
    }

    fn rejected() -> Outcome {
        Outcome::Rejected {
            reasons: vec![ProviderMessage {
                code: "test-code".into(),
                message: "test message".into(),
            }],
            cdr: vec![4, 5, 6],
        }
    }

    fn pending(ticket: &str) -> Outcome {
        Outcome::Pending {
            ticket: ticket.into(),
        }
    }

    fn not_processed() -> Outcome {
        Outcome::NotProcessed {
            reason: "connection refused".into(),
        }
    }

    fn unknown() -> Outcome {
        Outcome::UnknownDelivery {
            reason: "timeout".into(),
        }
    }

    fn observed(attempt: u32, outcome: Outcome) -> Delivery {
        Delivery {
            attempt,
            status: DeliveryStatus::Observed(outcome),
        }
    }

    fn submitting(attempt: u32) -> Delivery {
        Delivery {
            attempt,
            status: DeliveryStatus::Submitting,
        }
    }

    fn submit(current: &Delivery) -> Result<Delivery, TransitionError> {
        transition(current, DeliveryEvent::SubmitRequested)
    }

    fn receive(
        current: &Delivery,
        attempt: u32,
        outcome: Outcome,
    ) -> Result<Delivery, TransitionError> {
        transition(current, DeliveryEvent::OutcomeReceived { attempt, outcome })
    }

    #[test]
    fn provider_kind_uses_snake_case() {
        struct Serialized(ProviderKind);
        impl fmt::Display for Serialized {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.serialize(f)
            }
        }

        for (kind, name) in [(ProviderKind::Sunat, "sunat"), (ProviderKind::Ose, "ose")] {
            assert_eq!(Serialized(kind).to_string(), name);
            let deserializer: StrDeserializer<'_, ValueError> = name.into_deserializer();
            assert_eq!(ProviderKind::deserialize(deserializer), Ok(kind));
        }
    }

    #[test]
    fn exhausted_attempt_counter_never_wraps() {
        assert_eq!(
            submit(&observed(u32::MAX, not_processed())),
            Err(TransitionError::AttemptsExhausted)
        );
    }

    #[test]
    fn records_every_outcome_of_the_current_attempt() {
        let started = submit(&Delivery::default()).unwrap();
        assert_eq!(started, submitting(1));

        for outcome in [
            accepted(),
            rejected(),
            pending("t1"),
            not_processed(),
            unknown(),
        ] {
            assert_eq!(
                receive(&started, 1, outcome.clone()),
                Ok(observed(1, outcome))
            );
        }
    }

    #[test]
    fn final_decisions_cannot_be_overwritten_or_resubmitted() {
        for decision in [accepted(), rejected()] {
            let decided = observed(2, decision.clone());
            assert_eq!(submit(&decided), Err(TransitionError::AlreadyDecided));

            for attempt in [1, 2] {
                for late in [
                    accepted(),
                    rejected(),
                    pending("t1"),
                    not_processed(),
                    unknown(),
                ] {
                    let expected = if late == decision {
                        Ok(decided.clone())
                    } else {
                        Err(TransitionError::AlreadyDecided)
                    };
                    assert_eq!(receive(&decided, attempt, late), expected);
                }
            }
        }
    }

    #[test]
    fn unknown_delivery_requires_a_conclusive_lookup_before_resending() {
        let uncertain = observed(1, unknown());
        assert_eq!(submit(&uncertain), Err(TransitionError::LookupRequired));

        let still_uncertain = receive(&uncertain, 1, unknown()).unwrap();
        assert_eq!(
            submit(&still_uncertain),
            Err(TransitionError::LookupRequired)
        );

        let cleared = receive(&uncertain, 1, not_processed()).unwrap();
        assert_eq!(submit(&cleared), Ok(submitting(2)));
    }

    #[test]
    fn cannot_submit_while_an_outcome_is_awaited() {
        for current in [submitting(1), observed(1, pending("t1"))] {
            assert_eq!(submit(&current), Err(TransitionError::AwaitingOutcome));
        }
    }

    #[test]
    fn earlier_attempts_can_only_contribute_final_decisions() {
        let current = submitting(2);
        for outcome in [pending("t1"), not_processed(), unknown()] {
            assert_eq!(
                receive(&current, 1, outcome),
                Err(TransitionError::AttemptMismatch {
                    received: 1,
                    current: 2,
                })
            );
        }
        assert_eq!(
            receive(&current, 1, accepted()),
            Ok(observed(2, accepted()))
        );
    }

    #[test]
    fn outcomes_for_attempts_never_started_are_refused() {
        for (current, received) in [(Delivery::default(), 0), (submitting(1), 2)] {
            assert_eq!(
                receive(&current, received, accepted()),
                Err(TransitionError::AttemptMismatch {
                    received,
                    current: current.attempt,
                })
            );
        }
    }

    #[test]
    fn pending_ticket_is_kept_until_something_conclusive_arrives() {
        let waiting = observed(1, pending("t1"));
        assert_eq!(receive(&waiting, 1, unknown()), Ok(waiting.clone()));
        assert_eq!(receive(&waiting, 1, pending("t1")), Ok(waiting.clone()));
        assert_eq!(
            receive(&waiting, 1, pending("t2")),
            Err(TransitionError::TicketMismatch)
        );
        assert_eq!(
            receive(&waiting, 1, rejected()),
            Ok(observed(1, rejected()))
        );
    }

    struct StubProvider;

    impl InvoicingProvider for StubProvider {
        fn kind(&self) -> ProviderKind {
            ProviderKind::Ose
        }

        async fn submit(&self, document: &PackagedDocument) -> Outcome {
            pending(&document.document_id)
        }

        async fn lookup(&self, request: &LookupRequest) -> Result<Outcome, LookupError> {
            match request.ticket {
                Some(_) => Ok(accepted()),
                None => Err(LookupError {
                    reason: "no ticket".into(),
                }),
            }
        }
    }

    fn poll_ready<F: Future + Send>(future: F) -> F::Output {
        match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("stub futures never wait"),
        }
    }

    // Generic on purpose: the `Send` bound must come from the trait itself.
    fn submit_then_lookup<P: InvoicingProvider>(provider: &P) -> (Outcome, Outcome) {
        let document = PackagedDocument {
            document_id: "doc-1".into(),
            file_name: "doc-1.zip".into(),
            bytes: vec![0],
        };
        let submitted = poll_ready(provider.submit(&document));
        let request = LookupRequest {
            document_id: document.document_id,
            ticket: Some("doc-1".into()),
        };
        let found = poll_ready(provider.lookup(&request)).unwrap();
        (submitted, found)
    }

    #[test]
    fn trait_supports_async_fn_with_send_futures() {
        assert_eq!(StubProvider.kind(), ProviderKind::Ose);
        assert_eq!(
            submit_then_lookup(&StubProvider),
            (pending("doc-1"), accepted())
        );
    }
}
