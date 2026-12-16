use inference_connectors::{
    Choice, ChoiceId, Choices, DecisionId, DecisionRequest, RequestError, RequestPolicy,
};

/// TimeTug owns the decision vocabulary; the connector only validates its shape.
struct SameAppointment(RequestPolicy);

impl TryFrom<SameAppointment> for DecisionRequest {
    type Error = RequestError;

    fn try_from(SameAppointment(mut policy): SameAppointment) -> Result<Self, Self::Error> {
        policy.allow_abstention = false;
        let choices = [
            ("same", "Both events represent the same appointment."),
            ("different", "The events represent different appointments."),
            ("unsure", "There is not enough information to decide."),
        ];
        Ok(DecisionRequest {
            decision: DecisionId::parse("timetug.same_appointment.v1")?,
            question: "Do these events represent the same appointment?".into(),
            choices: Choices::new(
                choices
                    .into_iter()
                    .map(|(id, description)| Choice {
                        id: ChoiceId(id.into()),
                        description: description.into(),
                    })
                    .collect(),
            )?,
            evidence: Vec::new(),
            policy,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{DecisionRequest, SameAppointment};
    use inference_connectors::{BoxFuture, RequestControl, RequestError, RequestPolicy};
    use std::{sync::Arc, time::Instant};

    struct Idle;

    impl RequestControl for Idle {
        fn cancelled(&self) -> BoxFuture<'_, ()> {
            Box::pin(std::future::pending())
        }
        fn sleep_until(&self, _: Instant) -> BoxFuture<'_, ()> {
            Box::pin(std::future::pending())
        }
    }

    #[test]
    fn exact_version_and_choices() -> Result<(), RequestError> {
        let request = DecisionRequest::try_from(SameAppointment(RequestPolicy::new(
            Instant::now(),
            Arc::new(Idle),
        )))?;
        assert_eq!(request.decision.as_str(), "timetug.same_appointment.v1");
        let ids: Vec<_> = request
            .choices
            .items()
            .iter()
            .map(|c| c.id.0.as_str())
            .collect();
        assert_eq!(ids, ["same", "different", "unsure"]);
        Ok(())
    }

    #[test]
    fn unsure_is_a_choice_not_protocol_abstention() -> Result<(), RequestError> {
        let mut policy = RequestPolicy::new(Instant::now(), Arc::new(Idle));
        policy.allow_abstention = true;
        let request = DecisionRequest::try_from(SameAppointment(policy))?;
        assert!(!request.policy.allow_abstention);
        Ok(())
    }
}
