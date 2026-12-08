//! An agent can submit an engineering-value intent. It carries no ECU addresses or write authority.

const MAX_EVIDENCE: usize = 16;

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditIntent {
    pub(crate) session_id: String,
    pub(crate) profile_sha256: String,
    pub(crate) map_slot: Option<u8>,
    pub(crate) parameter_id: String,
    pub(crate) row: usize,
    pub(crate) column: usize,
    pub(crate) engineering_value: f64,
    pub(crate) evidence_sequences: Vec<u64>,
}

/// Construct from the currently authorized live snapshot and its bounded recent trace.
pub(super) struct EditScope<'a> {
    pub(super) session_id: &'a str,
    pub(super) profile_sha256: &'a str,
    pub(super) map_slot: Option<u8>,
    pub(super) recent_sequences: &'a [u64],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum IntentError {
    ChangedScope,
    InvalidEdit,
    EvidenceUnavailable,
}

impl std::fmt::Display for IntentError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::ChangedScope => "The ECU session, profile or map slot changed.",
            Self::InvalidEdit => "The proposal requires a named XDF parameter and a finite value.",
            Self::EvidenceUnavailable => "Select distinct samples from the current live trace.",
        })
    }
}

impl EditIntent {
    pub(super) fn validate(&self, context: &EditScope<'_>) -> Result<(), IntentError> {
        if self.session_id != context.session_id
            || self.profile_sha256 != context.profile_sha256
            || self.map_slot != context.map_slot
        {
            return Err(IntentError::ChangedScope);
        }
        if self.parameter_id.trim().is_empty()
            || self.parameter_id.len() > 256
            || !self.engineering_value.is_finite()
        {
            return Err(IntentError::InvalidEdit);
        }
        let evidence = &self.evidence_sequences;
        if evidence.is_empty()
            || evidence.len() > MAX_EVIDENCE
            || evidence.iter().enumerate().any(|(index, sequence)| {
                !context.recent_sequences.contains(sequence) || evidence[..index].contains(sequence)
            })
        {
            return Err(IntentError::EvidenceUnavailable);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proposal() -> EditIntent {
        EditIntent {
            session_id: "session-1".into(),
            profile_sha256: "profile-a".into(),
            map_slot: Some(1),
            parameter_id: "wgdc".into(),
            row: 1,
            column: 2,
            engineering_value: 0.42,
            evidence_sequences: vec![39, 40],
        }
    }

    fn context<'a>(recent: &'a [u64]) -> EditScope<'a> {
        EditScope {
            session_id: "session-1",
            profile_sha256: "profile-a",
            map_slot: Some(1),
            recent_sequences: recent,
        }
    }

    #[test]
    fn proposal_is_bound_to_current_session_profile_and_slot() {
        let proposal = proposal();
        let same = context(&[39, 40, 41]);
        assert_eq!(proposal.validate(&same), Ok(()));
        let new_slot = EditScope {
            map_slot: Some(2),
            ..same
        };
        assert_eq!(proposal.validate(&new_slot), Err(IntentError::ChangedScope));
        let new_session = EditScope {
            session_id: "session-2",
            ..same
        };
        assert_eq!(
            proposal.validate(&new_session),
            Err(IntentError::ChangedScope)
        );
        let new_profile = EditScope {
            profile_sha256: "profile-b",
            ..same
        };
        assert_eq!(
            proposal.validate(&new_profile),
            Err(IntentError::ChangedScope)
        );
    }

    #[test]
    fn requires_distinct_current_evidence_for_agent_proposals() {
        let mut proposal = proposal();
        assert_eq!(
            proposal.validate(&context(&[40, 41, 42])),
            Err(IntentError::EvidenceUnavailable)
        );
        proposal.evidence_sequences = vec![40, 40];
        assert_eq!(
            proposal.validate(&context(&[40, 41, 42])),
            Err(IntentError::EvidenceUnavailable)
        );
        proposal.evidence_sequences.clear();
        assert_eq!(
            proposal.validate(&context(&[40, 41, 42])),
            Err(IntentError::EvidenceUnavailable)
        );
    }

    #[test]
    fn rejects_nonfinite_engineering_values_before_the_encoder() {
        let mut proposal = proposal();
        proposal.engineering_value = f64::INFINITY;
        assert_eq!(
            proposal.validate(&context(&[39, 40, 41])),
            Err(IntentError::InvalidEdit)
        );
    }
}
