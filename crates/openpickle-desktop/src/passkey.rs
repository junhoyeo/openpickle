//! Pickle Passkey sign-in through the Windows WebAuthn API (`webauthn.dll`).
//!
//! The passkeys Pickle knows were saved by its phone app, so the desktop signs with the phone:
//! Windows Hello offers "iPhone, iPad, or Android device" and shows a QR code to scan (caBLE
//! hybrid, Windows 11 or a recent Windows 10). `openpickle_api` fetches the options and checks
//! that they are for `pickle.com`; this module only asks Windows for the assertion and writes
//! the `PublicKeyCredential` JSON that `login_with_passkey` sends.
//!
//! Windows hashes the client data itself, so the JSON built here is what the signature covers.

use base64::{
    Engine,
    engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD},
};
use serde_json::{Value, json};

/// What the WebAuthn request options ask the authenticator for.
#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub challenge: Vec<u8>,
    pub allow_credentials: Vec<Vec<u8>>,
    pub timeout_ms: u32,
    /// `WEBAUTHN_USER_VERIFICATION_REQUIREMENT_*`: 0 any, 1 required, 2 preferred, 3 discouraged.
    pub user_verification: u32,
}

/// What the authenticator returned, before it is encoded for the server.
pub struct Assertion {
    pub credential_id: Vec<u8>,
    pub authenticator_data: Vec<u8>,
    pub signature: Vec<u8>,
    pub user_handle: Vec<u8>,
    pub client_data_json: String,
}

/// Decodes base64url, padded or not; standard base64 is accepted too.
fn decode(value: &str) -> Option<Vec<u8>> {
    let trimmed = value.trim().trim_end_matches('=');
    URL_SAFE_NO_PAD
        .decode(trimmed)
        .or_else(|_| STANDARD_NO_PAD.decode(trimmed))
        .ok()
}

pub fn parse_request(options_json: &str) -> Result<Request, String> {
    let options: Value = serde_json::from_str(options_json)
        .map_err(|_| "Pickle sent passkey options this app cannot read.".to_owned())?;
    let challenge = options
        .get("challenge")
        .and_then(Value::as_str)
        .and_then(decode)
        .filter(|c| !c.is_empty())
        .ok_or("Pickle's passkey options carry no challenge.")?;
    let allow_credentials = options
        .get("allowCredentials")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| c.get("id").and_then(Value::as_str).and_then(decode))
        .collect();
    let timeout_ms = options
        .get("timeout")
        .and_then(Value::as_u64)
        .map_or(300_000, |t| t.clamp(30_000, 600_000) as u32);
    let user_verification = match options.get("userVerification").and_then(Value::as_str) {
        Some("required") => 1,
        Some("discouraged") => 3,
        _ => 2,
    };
    Ok(Request {
        challenge,
        allow_credentials,
        timeout_ms,
        user_verification,
    })
}

/// The `CollectedClientData` a browser would build for `navigator.credentials.get`.
pub fn client_data_json(challenge: &[u8], origin: &str) -> String {
    json!({
        "type": "webauthn.get",
        "challenge": URL_SAFE_NO_PAD.encode(challenge),
        "origin": origin,
        "crossOrigin": false,
    })
    .to_string()
}

/// The `PublicKeyCredential.toJSON()` shape: every binary field base64url without padding.
pub fn credential_json(assertion: &Assertion) -> String {
    let id = URL_SAFE_NO_PAD.encode(&assertion.credential_id);
    json!({
        "id": id,
        "rawId": id,
        "type": "public-key",
        "response": {
            "clientDataJSON": URL_SAFE_NO_PAD.encode(assertion.client_data_json.as_bytes()),
            "authenticatorData": URL_SAFE_NO_PAD.encode(&assertion.authenticator_data),
            "signature": URL_SAFE_NO_PAD.encode(&assertion.signature),
            "userHandle": (!assertion.user_handle.is_empty())
                .then(|| URL_SAFE_NO_PAD.encode(&assertion.user_handle)),
        },
        "clientExtensionResults": {},
    })
    .to_string()
}

/// Asks Windows for an assertion and returns the credential JSON. Blocks until the person
/// finishes or cancels the Windows Hello dialog, so call it off the async runtime.
#[cfg(windows)]
pub fn get_assertion(rp_id: &str, origin: &str, options_json: &str) -> Result<String, String> {
    use windows_sys::Win32::Networking::WindowsWebServices::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    const NTE_USER_CANCELLED: i32 = 0x8009_0036_u32 as i32;
    const NTE_NOT_FOUND: i32 = 0x8009_0011_u32 as i32;

    let request = parse_request(options_json)?;
    let client_data = client_data_json(&request.challenge, origin);
    let rp_id: Vec<u16> = rp_id.encode_utf16().chain([0]).collect();
    let mut client_data_bytes = client_data.clone().into_bytes();
    let webauthn_client_data = WEBAUTHN_CLIENT_DATA {
        dwVersion: WEBAUTHN_CLIENT_DATA_CURRENT_VERSION,
        cbClientDataJSON: client_data_bytes.len() as u32,
        pbClientDataJSON: client_data_bytes.as_mut_ptr(),
        pwszHashAlgId: WEBAUTHN_HASH_ALGORITHM_SHA_256,
    };
    let mut ids = request.allow_credentials;
    let mut credentials: Vec<WEBAUTHN_CREDENTIAL> = ids
        .iter_mut()
        .map(|id| WEBAUTHN_CREDENTIAL {
            dwVersion: WEBAUTHN_CREDENTIAL_CURRENT_VERSION,
            cbId: id.len() as u32,
            pbId: id.as_mut_ptr(),
            pwszCredentialType: WEBAUTHN_CREDENTIAL_TYPE_PUBLIC_KEY,
        })
        .collect();
    // Version 1 reads only the fields set below; the rest stay zero for later versions.
    let mut options: WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS = unsafe { std::mem::zeroed() };
    options.dwVersion = WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_1;
    options.dwTimeoutMilliseconds = request.timeout_ms;
    options.CredentialList = WEBAUTHN_CREDENTIALS {
        cCredentials: credentials.len() as u32,
        pCredentials: credentials.as_mut_ptr(),
    };
    // Any authenticator, so Windows offers the phone (hybrid) as well as security keys.
    options.dwAuthenticatorAttachment = WEBAUTHN_AUTHENTICATOR_ATTACHMENT_ANY;
    options.dwUserVerificationRequirement = request.user_verification;

    let mut result: *mut WEBAUTHN_ASSERTION = std::ptr::null_mut();
    let hr = unsafe {
        WebAuthNAuthenticatorGetAssertion(
            GetForegroundWindow(),
            rp_id.as_ptr(),
            &webauthn_client_data,
            &options,
            &mut result,
        )
    };
    if hr < 0 || result.is_null() {
        return Err(match hr {
            NTE_USER_CANCELLED => "Passkey sign-in was cancelled.".to_owned(),
            NTE_NOT_FOUND => {
                "No passkey for Pickle was found. Add one in the Pickle app first.".to_owned()
            }
            _ => format!("Windows could not use a passkey ({}).", error_name(hr)),
        });
    }
    let bytes = |pointer: *mut u8, len: u32| {
        if pointer.is_null() || len == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts(pointer, len as usize) }.to_vec()
        }
    };
    let assertion = unsafe {
        let a = &*result;
        let assertion = Assertion {
            credential_id: bytes(a.Credential.pbId, a.Credential.cbId),
            authenticator_data: bytes(a.pbAuthenticatorData, a.cbAuthenticatorData),
            signature: bytes(a.pbSignature, a.cbSignature),
            user_handle: bytes(a.pbUserId, a.cbUserId),
            client_data_json: client_data,
        };
        WebAuthNFreeAssertion(result);
        assertion
    };
    Ok(credential_json(&assertion))
}

#[cfg(windows)]
fn error_name(hr: i32) -> String {
    let name =
        unsafe { windows_sys::Win32::Networking::WindowsWebServices::WebAuthNGetErrorName(hr) };
    if name.is_null() {
        return format!("0x{:08X}", hr as u32);
    }
    let len = (0..).take_while(|&i| unsafe { *name.add(i) } != 0).count();
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(name, len) })
}

#[cfg(not(windows))]
pub fn get_assertion(_rp_id: &str, _origin: &str, _options_json: &str) -> Result<String, String> {
    Err("Passkey sign-in is available on Windows only.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_live_options_shape() {
        let request = parse_request(
            r#"{"challenge":"Y2hhbGxlbmdl","rpId":"pickle.com","allowCredentials":[{"id":"AQID","type":"public-key"}],"timeout":300000,"userVerification":"discouraged"}"#,
        )
        .unwrap();
        assert_eq!(
            request,
            Request {
                challenge: b"challenge".to_vec(),
                allow_credentials: vec![vec![1, 2, 3]],
                timeout_ms: 300_000,
                user_verification: 3,
            }
        );
        assert!(parse_request(r#"{"rpId":"pickle.com"}"#).is_err());
        assert!(parse_request("not json").is_err());
    }

    #[test]
    fn client_data_is_what_a_browser_signs() {
        let data: Value =
            serde_json::from_str(&client_data_json(b"challenge", "https://pickle.com")).unwrap();
        assert_eq!(data["type"], "webauthn.get");
        assert_eq!(data["challenge"], "Y2hhbGxlbmdl");
        assert_eq!(data["origin"], "https://pickle.com");
        assert_eq!(data["crossOrigin"], false);
    }

    #[test]
    fn credential_passes_the_api_check() {
        let credential = credential_json(&Assertion {
            credential_id: vec![1, 2, 3],
            authenticator_data: vec![4],
            signature: vec![5],
            user_handle: vec![],
            client_data_json: "{}".to_owned(),
        });
        openpickle_api::passkey::validate_credential(&credential).unwrap();
        let value: Value = serde_json::from_str(&credential).unwrap();
        assert_eq!(value["id"], "AQID");
        assert_eq!(value["response"]["clientDataJSON"], "e30");
        assert!(value["response"]["userHandle"].is_null());
    }
}
