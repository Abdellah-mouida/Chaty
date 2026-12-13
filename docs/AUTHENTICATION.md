# Authentication

Chaty uses the official OpenAI Codex App Server authentication lifecycle with one central, authoritative `AuthFlowState` state machine (`Unauthenticated`, `StartingLogin`, `WaitingForBrowser`, `WaitingForDeviceCode`, `VerifyingAuthentication`, `Authenticated`, `RefreshingSession`, `ApiKeyBlocked`, `RuntimeUnavailable`, `AuthenticationExpired`, `AuthenticationError`):

1. **Mandatory Authentication Gate**:
   - Chaty requires an authenticated ChatGPT account before entering the main conversation interface.
   - If authentication is cancelled (`Esc`) or expires, the user returns to the Welcome screen while preserving any unsent composer draft.
2. **Non-Blocking Browser OAuth (`account/login/start` `{ "type": "chatgpt", "appBrand": "chatgpt" }`)**:
   - Immediately transitions the UI to `StartingLogin` and then `WaitingForBrowser` with step-by-step progress indicators.
   - Validates the HTTPS `authUrl` and opens the default browser via `xdg-open` / `gio` in a background task without blocking the TUI event loop. Provides a copy-URL fallback if browser launch fails.
   - Synchronizes via both App Server notifications (`account/updated` parsing v2 `{ authMode, planType }` payloads and `account/login/completed`) and non-blocking `account/read` polling.
   - Transitions to `Authenticated` **only** after `account/read` confirms an active ChatGPT account, then hydrates models, rate limits, history, and MCP status in the background.
3. **Device Code (`account/login/start` `{ "type": "chatgptDeviceCode" }`)**:
   - Useful over SSH or headless Kali sessions.
   - Displays `verificationUrl` and one-time `userCode` without logging secrets.
4. **API-Key Guard**:
   - Chaty strips `OPENAI_API_KEY` from the child App Server environment and blocks `apiKey` account mode to guarantee the user is never billed unexpected API charges.
5. **Logout**:
   - `chaty logout` or Settings → Accounts → Sign Out invokes `account/logout` without touching unrelated Codex configuration.
6. **Multi-Account Management (Isolated `CODEX_HOME` Profiles)**:
   - Chaty allows registering multiple independent ChatGPT/Codex accounts in **Settings → Accounts** (or `/accounts`).
   - Each additional profile uses its own `0700` directory under `~/.local/share/chaty/accounts/<id>/` passed via `CODEX_HOME` when spawning `codex app-server`. Chaty never scrapes cookies, reads passwords, or stores OAuth tokens in SQLite.
   - Switching accounts is strictly manual: Chaty shuts down the previous runtime, clears active conversation/model/quota state to prevent cross-account thread leakage, and verifies the selected profile independently. Chaty never rotates accounts automatically to evade quotas or rate limits.
