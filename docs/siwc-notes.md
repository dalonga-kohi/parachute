# Sign in with ChatGPT — how Parachute uses it

Summary, in our own words, of the rules Parachute follows for "ChatGPT plan usage" in open-source,
locally run apps. The source of truth is OpenAI's developer documentation for Sign in with ChatGPT.

## Registration and host identity
- Each install keeps one stable, opaque host id (`urn:uuid:<v4>`) in `%APPDATA%\Parachute\host_id`.
  It is created before the first sign-in, never derived from user data, and reused forever on this PC.
- The first sign-in for an account registers a new client: `client_id=dynamic_agent_client`,
  `agent_name_hint=Parachute`, plus the host id. The callback returns the issued client id (`oaiapp_…`),
  which is saved with that account and used for every later sign-in and refresh.
- Re-authorizing a saved account uses its issued client id, the retained ID token as `id_token_hint`
  and its email as `login_hint` (no name hint). If the returned client id or account differs, nothing is replaced.

## Authorization request
- System browser → `https://auth.openai.com/api/accounts/authorize`, Authorization Code + PKCE (S256),
  fresh `state` and `nonce` per attempt.
- Redirect: loopback `http://127.0.0.1:<port>/auth/callback` (1455 preferred; only the port may change;
  never `localhost`). The listener is started before the browser opens.
- Scopes: `openid profile email offline_access resource.invoke chatgpt.tokens.use.direct`,
  `resource=https://api.openai.com/v1`.
- `prompt=consent` is sent only when the user re-enables plan usage after declining it.

## Tokens
- Code exchange and refresh: form POST to `https://auth.openai.com/api/accounts/oauth/token`
  with the issued client id and `resource`; no client secret. Refresh omits `scope`.
- The ID token is verified against the issuer's JWKS (RS256, issuer, audience = issued client id,
  expiry, nonce). Plan usage is enabled only if the granted scopes contain `chatgpt.tokens.use.direct`.
- Access tokens last 1 hour; refresh tokens 30 days and rotate on every refresh. Parachute refreshes
  5 minutes before expiry, one refresh at a time, and saves the new token set together.
- Refresh failures such as `invalid_grant` or `refresh_token_reused` clear the tokens and ask the
  user to sign in again; network or 5xx failures keep the credentials.
- Credentials are stored per client id in `%APPDATA%\Parachute\accounts\*.bin`, sealed with DPAPI,
  written atomically. Tokens are never logged.
- Sign-out revokes the refresh token at the issuer's revocation endpoint, then clears local tokens while
  keeping the client id and host id for a later sign-in.

## Inference rules
- Only `POST /v1/responses` (HTTP streaming) and the Responses WebSocket mode are used, with
  `store: false`. HTTP requests always set `stream: true` and resend the full input; WebSocket turns
  may continue with `previous_response_id` only on the same connection.
- Fields the route rejects are never sent (temperature, top_p, max_output_tokens, metadata, user,
  truncation, background, conversation, prompt, …). System-role messages are not used; instructions go
  in `instructions`.
- Function tools are grouped in a namespace. Hosted tools (computer use, file search, code interpreter,
  image generation, hosted MCP) are not available, and audio/video input is not supported: screen
  frames are sent as images, and speech is transcribed locally.
- Plan-usage errors stop the request; Parachute never silently switches to another billing path.
  A usage-limit error points the user to https://chatgpt.com/settings/usage.
