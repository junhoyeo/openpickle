//! Pickle Passkey sign-in through the Windows WebAuthn API (`webauthn.dll`).
//!
//! Windows chooses which authenticators to offer. A phone passkey can be used only when the
//! native dialog offers a phone option. `openpickle_api` fetches the options and checks that
//! they are for `pickle.com`; this module asks Windows for the assertion and encodes it.
//!
//! Windows hashes the client data itself, so the JSON built here is what the signature covers.

use base64::{
    Engine,
    engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD},
};
use serde_json::{Value, json};

#[cfg(windows)]
use windows_sys::{
    Win32::{
        Foundation::{HWND, NTE_NOT_FOUND, NTE_USER_CANCELLED},
        Networking::WindowsWebServices::*,
        UI::WindowsAndMessaging::IsWindow,
    },
    core::{GUID, HRESULT, PCWSTR},
};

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
    let invalid_credentials = "Pickle sent an invalid passkey credential list.";
    let allow_credentials = match options.get("allowCredentials") {
        None => Vec::new(),
        Some(list) => list
            .as_array()
            .ok_or(invalid_credentials)?
            .iter()
            .map(|entry| {
                if entry.get("type").and_then(Value::as_str) != Some("public-key") {
                    return Err(invalid_credentials);
                }
                entry
                    .get("id")
                    .and_then(Value::as_str)
                    .and_then(decode)
                    .filter(|id| !id.is_empty())
                    .ok_or(invalid_credentials)
            })
            .collect::<Result<_, _>>()?,
    };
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

#[cfg(windows)]
type GetAssertion = unsafe extern "system" fn(
    HWND,
    PCWSTR,
    *const WEBAUTHN_CLIENT_DATA,
    *const WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS,
    *mut *mut WEBAUTHN_ASSERTION,
) -> HRESULT;

#[cfg(windows)]
struct WebAuthn {
    get_assertion: GetAssertion,
    free_assertion: unsafe extern "system" fn(*const WEBAUTHN_ASSERTION),
    get_cancellation_id: unsafe extern "system" fn(*mut GUID) -> HRESULT,
    cancel_operation: unsafe extern "system" fn(*const GUID) -> HRESULT,
    error_name: unsafe extern "system" fn(HRESULT) -> PCWSTR,
    version: u32,
    _library: libloading::os::windows::Library,
}

#[cfg(windows)]
impl WebAuthn {
    fn load(name: &str) -> Result<Self, libloading::Error> {
        // Don't import webauthn.dll at process startup; older Windows may not have it.
        // Restrict the lookup to System32 rather than searching the app directory or PATH.
        unsafe {
            let library = libloading::os::windows::Library::load_with_flags(
                name,
                libloading::os::windows::LOAD_LIBRARY_SEARCH_SYSTEM32,
            )?;
            let get_api_version: unsafe extern "system" fn() -> u32 =
                *library.get(b"WebAuthNGetApiVersionNumber\0")?;
            Ok(Self {
                version: get_api_version(),
                get_assertion: *library.get(b"WebAuthNAuthenticatorGetAssertion\0")?,
                free_assertion: *library.get(b"WebAuthNFreeAssertion\0")?,
                get_cancellation_id: *library.get(b"WebAuthNGetCancellationId\0")?,
                cancel_operation: *library.get(b"WebAuthNCancelCurrentOperation\0")?,
                error_name: *library.get(b"WebAuthNGetErrorName\0")?,
                _library: library,
            })
        }
    }
}

#[cfg(windows)]
fn webauthn() -> Option<&'static WebAuthn> {
    static API: std::sync::OnceLock<Option<WebAuthn>> = std::sync::OnceLock::new();
    API.get_or_init(|| WebAuthn::load("webauthn.dll").ok())
        .as_ref()
}

#[cfg(windows)]
pub fn is_available() -> bool {
    webauthn().is_some_and(|api| supports_phone_passkeys(api.version))
}

#[cfg(windows)]
fn supports_phone_passkeys(version: u32) -> bool {
    // Chromium uses API version 7 as the floor for Windows' native hybrid authenticator.
    version >= WEBAUTHN_API_VERSION_7
}

#[cfg(windows)]
struct CancelAssertion {
    cancel_operation: unsafe extern "system" fn(*const GUID) -> HRESULT,
    id: Option<GUID>,
}

#[cfg(windows)]
impl Drop for CancelAssertion {
    fn drop(&mut self) {
        if let Some(id) = &self.id {
            unsafe { (self.cancel_operation)(id) };
        }
    }
}

/// Asks Windows for an assertion, cancelling the native prompt if the request is dropped.
#[cfg(windows)]
pub async fn get_assertion(
    owner_hwnd: std::num::NonZeroIsize,
    rp_id: String,
    origin: String,
    options_json: String,
) -> Result<String, String> {
    let api = webauthn()
        .filter(|api| supports_phone_passkeys(api.version))
        .ok_or("Windows passkey sign-in is unavailable. Use another sign-in method.")?;
    let request = parse_request(&options_json)?;
    let mut id = GUID::default();
    if unsafe { (api.get_cancellation_id)(&mut id) } < 0 {
        return Err("Could not start Windows passkey sign-in. Use another sign-in method.".into());
    }
    let mut cancel = CancelAssertion {
        cancel_operation: api.cancel_operation,
        id: Some(id),
    };
    let (send, reply) = tokio::sync::oneshot::channel();
    // A modal picker must not keep the Tokio runtime waiting at shutdown.
    std::thread::Builder::new()
        .name("passkey".into())
        .spawn(move || {
            let result = native_assertion(api, owner_hwnd, id, &rp_id, &origin, request, || {
                send.is_closed()
            });
            let _ = send.send(result);
        })
        .map_err(|_| "Could not start Windows passkey sign-in.")?;
    let result = reply.await;
    cancel.id = None;
    result.map_err(|_| "Passkey sign-in stopped unexpectedly.".to_owned())?
}

#[cfg(windows)]
fn cancellable_options(id: &mut GUID) -> WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS {
    WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS {
        // The API ignores pCancellationId in assertion options before version 3.
        dwVersion: WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_3,
        pCancellationId: id,
        ..Default::default()
    }
}

#[cfg(windows)]
fn native_assertion(
    api: &WebAuthn,
    owner_hwnd: std::num::NonZeroIsize,
    mut cancellation_id: GUID,
    rp_id: &str,
    origin: &str,
    request: Request,
    is_cancelled: impl FnOnce() -> bool,
) -> Result<String, String> {
    let owner = owner_hwnd.get() as HWND;
    if unsafe { IsWindow(owner) } == 0 {
        return Err("The sign-in window is no longer available.".to_owned());
    }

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
    let mut options = cancellable_options(&mut cancellation_id);
    options.dwTimeoutMilliseconds = request.timeout_ms;
    options.CredentialList = WEBAUTHN_CREDENTIALS {
        cCredentials: credentials.len() as u32,
        pCredentials: credentials.as_mut_ptr(),
    };
    // Leave the choice of authenticator to the native Windows dialog.
    options.dwAuthenticatorAttachment = WEBAUTHN_AUTHENTICATOR_ATTACHMENT_ANY;
    options.dwUserVerificationRequirement = request.user_verification;

    if is_cancelled() {
        return Err("Passkey sign-in was cancelled.".into());
    }
    let mut result: *mut WEBAUTHN_ASSERTION = std::ptr::null_mut();
    let hr = unsafe {
        (api.get_assertion)(
            owner,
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
                "No Pickle passkey was found on the available devices. Try another sign-in method."
                    .to_owned()
            }
            _ => format!(
                "Windows could not use a passkey ({}). Try another sign-in method.",
                error_name(api, hr)
            ),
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
        // Older DLLs may return a shorter assertion. Read only version 1 fields without
        // creating a reference to the full struct from the current SDK.
        let assertion = Assertion {
            credential_id: bytes((*result).Credential.pbId, (*result).Credential.cbId),
            authenticator_data: bytes((*result).pbAuthenticatorData, (*result).cbAuthenticatorData),
            signature: bytes((*result).pbSignature, (*result).cbSignature),
            user_handle: bytes((*result).pbUserId, (*result).cbUserId),
            client_data_json: client_data,
        };
        (api.free_assertion)(result);
        assertion
    };
    Ok(credential_json(&assertion))
}

#[cfg(windows)]
fn error_name(api: &WebAuthn, hr: HRESULT) -> String {
    let name = unsafe { (api.error_name)(hr) };
    if name.is_null() {
        return format!("0x{:08X}", hr as u32);
    }
    let len = (0..).take_while(|&i| unsafe { *name.add(i) } != 0).count();
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(name, len) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn unavailable_native_api_does_not_require_a_dialog() {
        assert!(matches!(
            WebAuthn::load("openpickle-test-missing-webauthn.dll"),
            Err(libloading::Error::LoadLibraryExW { .. })
        ));
        assert!(matches!(
            WebAuthn::load("kernel32.dll"),
            Err(libloading::Error::GetProcAddress { .. })
        ));
    }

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
    fn rejects_invalid_allow_lists_instead_of_requesting_any_passkey() {
        for allow_list in [
            json!(null),
            json!({"id": "AQID", "type": "public-key"}),
            json!([{"type": "public-key"}]),
            json!([{"id": "", "type": "public-key"}]),
            json!([{"id": "AQID", "type": "other"}]),
            json!([{"id": "AQID", "type": "public-key"}, {"id": "?", "type": "public-key"}]),
        ] {
            let options = json!({"challenge": "AQID", "allowCredentials": allow_list});
            assert!(parse_request(&options.to_string()).is_err());
        }
        for options in [
            r#"{"challenge":"AQID"}"#,
            r#"{"challenge":"AQID","allowCredentials":[]}"#,
        ] {
            assert!(parse_request(options).unwrap().allow_credentials.is_empty());
        }
    }

    #[cfg(windows)]
    #[test]
    fn phone_passkey_support_requires_native_hybrid() {
        assert!(!supports_phone_passkeys(WEBAUTHN_API_VERSION_6));
        assert!(supports_phone_passkeys(WEBAUTHN_API_VERSION_7));
    }

    #[cfg(windows)]
    #[test]
    fn pending_dialog_is_cancelled_when_dropped() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static CANCELLED_ID: AtomicU32 = AtomicU32::new(0);
        unsafe extern "system" fn record(id: *const GUID) -> HRESULT {
            CANCELLED_ID.store(unsafe { (*id).data1 }, Ordering::Relaxed);
            0
        }

        let pending = |data1| CancelAssertion {
            cancel_operation: record,
            id: Some(GUID {
                data1,
                ..Default::default()
            }),
        };
        let mut dialog = pending(1);
        let id = dialog.id.as_mut().unwrap();
        let options = cancellable_options(id);
        assert!(options.dwVersion >= WEBAUTHN_AUTHENTICATOR_GET_ASSERTION_OPTIONS_VERSION_3);
        assert!(std::ptr::eq(options.pCancellationId, id));
        drop(dialog);
        assert_eq!(CANCELLED_ID.load(Ordering::Relaxed), 1);
        let mut completed = pending(2);
        completed.id = None;
        drop(completed);
        assert_eq!(CANCELLED_ID.load(Ordering::Relaxed), 1);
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
