# Email verification and passkeys

Merge notes: the "Security model" sections below belong in `docs/SECURITY-MODEL.md` (after
*Session protection*), the endpoint table in `docs/API.md` (Authentication).

## Security model

### Email verification

- When SMTP is configured (`SMTP_URL`), registration emails a confirmation link. The token sits in
  the URL fragment (never in requests or `Referer`), works once and expires after 48 hours; only its
  SHA-256 is stored. A new link replaces the previous one; resending is limited to 3 per hour.
- Until the address is confirmed, the account can sign in but cannot **create a company** or
  **accept an invitation** (`403 email_unverified`), so nobody can attach company keys to an address
  they do not control. Completing an emailed password reset also confirms the address.
- Without SMTP there is no way to verify, so verification is off and every account counts as
  verified. Accounts that existed before this feature are marked verified by the migration.

### Passkeys

- A passkey is a WebAuthn discoverable credential (`residentKey: required`) created with
  `userVerification: required` and the **PRF extension**. No attestation is requested.
- The user's X25519 secret (the key that unwraps company keys) gets one extra wrapping per passkey:
  `KEK = HKDF-SHA256(ikm = PRF output, salt = credential id, info = "einv passkey kek v1")`,
  XChaCha20-Poly1305 with AAD `passkey-secret:{user}:{credential id}`. The PRF output is computed
  inside the authenticator from a secret that never leaves it, only after user verification; the
  browser sends it over TLS with the sign-in and the server forgets it with the request. The database
  holds only `wrapped_secret`, so a dump unlocks nothing. This keeps the "no master key" property.
- Authenticators without PRF are refused (client-side when the browser says so, server-side always),
  because they could sign in but not open any data.
- Sign-in is usernameless. The server checks: clientDataJSON type, **single-use challenge** (random
  32 bytes, SHA-256 stored, 5 minutes, deleted on first use even if a later check fails), origin equal
  to `PUBLIC_URL`'s origin, no cross-origin; authenticator data RP-id hash (host of `PUBLIC_URL`),
  user-present and user-verified flags; the ES256 (P-256) or EdDSA (Ed25519) signature over
  `authData || SHA-256(clientDataJSON)`; a non-increasing signature counter (when either side is
  non-zero) is treated as a cloned authenticator and refused; the user handle must match.
  The unwrapped secret must match the user's current public key.
- The resulting session is created exactly like a password sign-in (device key, fingerprint, IP
  binding, audit `user.login` with `method: passkey`). Because a passkey with user verification is
  possession + biometrics/PIN, TOTP is not asked.
- A second factor is mandatory (docs/SECURITY-MODEL.md, "Multi-factor authentication"). An account
  whose only factor is passkeys cannot sign in with the password alone (`401 passkey_required`), and
  its last passkey cannot be removed unless TOTP is on (`422 last_factor`). Registering a passkey in a
  restricted session (no factor yet) turns it into a full one.
- Adding a passkey requires the password again; every add/remove is audited. Password reset by
  email and recovery-key restore create a new key pair, so they delete the user's passkeys (they
  wrap the old secret). A password change does not affect passkeys.
- `PUBLIC_URL` must be the exact origin users open (scheme, host, port). Changing the domain makes
  existing passkeys unusable (WebAuthn binds them to the RP id).

### Browser support (PRF)

PRF works with: iCloud Keychain (Safari 18+, iOS/macOS 15+), Google Password Manager (Chrome/Edge on
Android, macOS, Windows, Linux), 1Password and other providers that implement PRF, and FIDO2
security keys with `hmac-secret` (YubiKey 5 etc.) in Chromium browsers. Windows Hello's own
authenticator and Firefox support depend on the version; when PRF is missing the user sees a clear
message and sets up an authenticator app instead. If an authenticator returns PRF only during assertions, the
client asks once more right after creation.

Not supported: RS256 (RSA) credentials, attestation verification, conditional UI (autofill), a
recovery path through passkeys (the recovery key stays the way back).

## API

| Method | Path | Auth | Body | Response |
| ------ | ---- | ---- | ---- | -------- |
| POST | `/api/auth/verify-email` | – | `{ token }` | `204`; `422 token invalid` |
| POST | `/api/auth/verify-email/resend` | session | – | `204`; `429` after 3 per hour |
| POST | `/api/auth/passkeys/options` | session | `{ password }` | creation options (`challenge`, `rp`, `user`, `pubKeyCredParams`, `authenticatorSelection`, `excludeCredentials`, `prfSalt`, all binary values base64url) |
| POST | `/api/auth/passkeys` | session | `{ name, credential_id, client_data_json, attestation_object, prf }` (base64url) | `201 { id, name }`; `422 passkey_prf_unsupported`; `401 passkey_challenge / passkey_origin / passkey_invalid / passkey_user_verification`; `409 passkey_exists` |
| GET | `/api/auth/passkeys` | session | – | `[{ id, name, created_at, last_used_at }]` |
| PATCH | `/api/auth/passkeys/:id` | session | `{ name }` | `204` |
| DELETE | `/api/auth/passkeys/:id` | session | – | `204` |
| POST | `/api/auth/passkey/options` | – | `{}` | `{ challenge, rpId, userVerification, timeout, prfSalt }` |
| POST | `/api/auth/passkey/login` | – | `{ credential_id, client_data_json, authenticator_data, signature, user_handle?, prf, device_key, fingerprint }` | like `/api/auth/login`; `401 passkey_unknown / passkey_cloned / passkey_unlock_failed / …` |

`GET /api/me` → `user.email_verified` (always `true` without SMTP) and `user.passkeys` (count).
`POST /api/companies` and `POST /api/invitations/accept` → `403 email_unverified` until confirmed.
