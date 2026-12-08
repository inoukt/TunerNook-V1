use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Read {
    Strategy,
    Tel1,
    ShadowHeader,
    Map,
    Baro,
    Throttle,
    LegacyRpm,
    LegacyLoad,
    LegacyKnock,
    LegacyTemperatures,
    LegacyRailActual,
    LegacyRailRequested,
    LegacyLambda,
    LegacyWotLambda,
    LegacyTipActual,
    LegacyTipRequested,
}

impl Read {
    pub fn payload(self) -> Vec<u8> {
        let (address, length): (u32, u8) = match self {
            Self::Strategy => (0x0001_008b, 14),
            Self::Tel1 => (0x0080_be00, 96),
            Self::ShadowHeader => (0x0080_b000, 24),
            Self::Map => return vec![0x01, 0x0b],
            Self::Baro => return vec![0x01, 0x33],
            Self::Throttle => return vec![0x01, 0x11],
            Self::LegacyRpm => (0x0080_383c, 4),
            Self::LegacyLoad => (0x0080_3c50, 4),
            Self::LegacyKnock => (0x0080_3b5c, 4),
            Self::LegacyTemperatures => (0x0080_0a58, 16),
            Self::LegacyRailActual => (0x0080_2f64, 4),
            Self::LegacyRailRequested => (0x0080_3000, 4),
            Self::LegacyLambda => (0x0080_272c, 4),
            Self::LegacyWotLambda => (0x0080_3704, 4),
            Self::LegacyTipActual => (0x0080_3fe0, 4),
            Self::LegacyTipRequested => (0x0080_41d8, 4),
        };
        let mut request = vec![0x23, 0x14];
        request.extend(address.to_be_bytes());
        request.push(length);
        request
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Open,
    Read { item: Read },
    KeepAlive,
    Close,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Driver {
    pub firmware: String,
    pub dll: String,
    pub api: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Opened { driver: Driver },
    Data { bytes: Vec<u8> },
    Unavailable { code: u8 },
    Timeout,
    Ok,
    Error { message: String },
}

#[derive(Debug, PartialEq)]
pub enum Response<'a> {
    Positive(&'a [u8]),
    Pending,
    Negative(u8),
    Unrelated,
}

pub fn classify<'a>(request: &[u8], response: &'a [u8]) -> Response<'a> {
    let Some(&service) = request.first() else {
        return Response::Unrelated;
    };
    match response {
        [0x7f, answered, 0x78] if *answered == service => Response::Pending,
        [0x7f, answered, code] if *answered == service => Response::Negative(*code),
        [success, ..] if *success == service.wrapping_add(0x40) => {
            if matches!(service, 0x01 | 0x10 | 0x3e) && response.get(1) != request.get(1) {
                return Response::Unrelated;
            }
            Response::Positive(response)
        }
        _ => Response::Unrelated,
    }
}
pub fn timeout_outcome(request: &[u8], pending: bool) -> Result<Reply, &'static str> {
    if pending {
        return Err("ECU response remained pending past the diagnostic deadline.");
    }
    // A 0x63 positive response omits the requested address. A late response could
    // otherwise be assigned to the next memory read with the same length.
    if request.first() == Some(&0x23) {
        return Err("ECU memory read timed out; reconnect before requesting more data.");
    }
    Ok(Reply::Timeout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambiguous_memory_read_timeout_requires_a_fresh_diagnostic_connection() {
        assert!(timeout_outcome(&Read::LegacyLambda.payload(), false).is_err());
        assert!(timeout_outcome(&[0x01, 0x11], true).is_err());
        assert_eq!(timeout_outcome(&[0x01, 0x11], false), Ok(Reply::Timeout));
    }

    #[test]
    fn wire_accepts_only_fixed_read_operations() {
        assert!(serde_json::from_str::<Request>(
            r#"{"kind":"read","item":"tel1","address":13418496}"#
        )
        .is_err());
        assert!(serde_json::from_str::<Request>(r#"{"kind":"write","bytes":[61]}"#).is_err());
        let request = serde_json::from_str::<Request>(r#"{"kind":"read","item":"tel1"}"#).unwrap();
        assert_eq!(request, Request::Read { item: Read::Tel1 });
        assert_eq!(
            Read::Tel1.payload(),
            [0x23, 0x14, 0x00, 0x80, 0xbe, 0x00, 96]
        );
    }

    #[test]
    fn responses_are_matched_to_the_outstanding_request() {
        assert_eq!(
            classify(&[0x01, 0x0b], &[0x41, 0x33, 99]),
            Response::Unrelated
        );
        assert_eq!(
            classify(&[0x01, 0x0b], &[0x7f, 0x23, 0x78]),
            Response::Unrelated
        );
        assert_eq!(
            classify(&[0x23, 0x14], &[0x7f, 0x23, 0x78]),
            Response::Pending
        );
        assert_eq!(
            classify(&[0x01, 0x0b], &[0x41, 0x0b, 111]),
            Response::Positive(&[0x41, 0x0b, 111])
        );
        assert_eq!(
            classify(&[0x23, 0x14], &[0x7f, 0x23, 0x31]),
            Response::Negative(0x31)
        );
    }
}
