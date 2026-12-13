use chaty::codex::{CodexClient, CodexEvent};
use chaty::domain::{ApprovalChoice, AuthStatus};
use tempfile::tempdir;

#[tokio::test]
async fn mock_app_server_protocol_lifecycle() {
    let dir = tempdir().unwrap();
    let mock_js = dir.path().join("mock-app-server.mjs");
    std::fs::write(
        &mock_js,
        r#"
import readline from 'node:readline';

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const send = (obj) => process.stdout.write(JSON.stringify(obj) + '\n');

let approvalDecisionReceived = null;

rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    send({ id: msg.id, result: { codexHome: '/tmp/mock-codex', platformFamily: 'unix', platformOs: 'linux', userAgent: 'mock-codex/0.1' } });
  } else if (msg.method === 'account/read') {
    const mode = process.env.MOCK_AUTH_MODE || 'chatgpt';
    if (mode === 'apiKey') {
      send({ id: msg.id, result: { account: { type: 'apiKey' }, requiresOpenaiAuth: true } });
    } else {
      send({ id: msg.id, result: { account: { type: 'chatgpt', email: 'user@example.com', planType: 'plus' }, requiresOpenaiAuth: true } });
    }
  } else if (msg.method === 'model/list') {
    send({ id: msg.id, result: { data: [{ id: 'm1', model: 'gpt-5-codex', displayName: 'GPT-5 Codex', description: 'Included', hidden: false, isDefault: true, defaultReasoningEffort: 'medium', supportedReasoningEfforts: [] }], nextCursor: null } });
  } else if (msg.method === 'thread/start') {
    send({ id: msg.id, result: { thread: { id: 'thr-1', preview: '', createdAt: 1700000000, updatedAt: 1700000000, model: 'gpt-5-codex', modelProvider: 'openai' } } });
  } else if (msg.method === 'turn/start') {
    send({ id: msg.id, result: { turn: { id: 'turn-1', status: 'inProgress', items: [] } } });
    send({ method: 'turn/started', params: { threadId: 'thr-1', turn: { id: 'turn-1' } } });
    send({ method: 'item/agentMessage/delta', params: { threadId: 'thr-1', turnId: 'turn-1', itemId: 'item-1', delta: 'Hello ' } });
    send({ method: 'item/agentMessage/delta', params: { threadId: 'thr-1', turnId: 'turn-1', itemId: 'item-1', delta: 'world!' } });
    send({ id: 9001, method: 'item/commandExecution/requestApproval', params: { threadId: 'thr-1', turnId: 'turn-1', itemId: 'cmd-1', command: 'ls', cwd: '/tmp', reason: 'test' } });
  } else if (msg.id === 9001 && msg.result) {
    approvalDecisionReceived = msg.result.decision;
    send({ method: 'turn/completed', params: { threadId: 'thr-1', turn: { id: 'turn-1', status: 'failed', error: { message: 'Weekly quota reached: ' + approvalDecisionReceived, codexErrorInfo: 'usageLimitExceeded' } } } });
  } else if (msg.method === 'mcpServerStatus/list') {
    send({ id: msg.id, result: { data: [{ name: 'docs', authStatus: 'unsupported', runtimeStatus: 'connected', tools: { search: { name: 'search', description: 'Search docs' } }, resources: [], resourceTemplates: [] }], nextCursor: null } });
  }
});
"#,
    )
    .unwrap();

    let (client, mut rx) = CodexClient::spawn_command(
        std::path::Path::new("node"),
        &[mock_js.to_string_lossy().to_string()],
    )
    .await
    .unwrap();

    let init = client.initialize().await.unwrap();
    assert_eq!(init.user_agent, "mock-codex/0.1");

    let auth = client.account_read(false).await.unwrap();
    assert!(matches!(auth, AuthStatus::Authenticated { .. }));

    let models = client.model_list().await.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].model, "gpt-5-codex");

    let conv = client
        .thread_start(Some("gpt-5-codex"), "/tmp", "untrusted", "read-only")
        .await
        .unwrap();
    assert_eq!(conv.id, "thr-1");

    let turn_id = client
        .turn_start("thr-1", "hi", Some("gpt-5-codex"), Some("untrusted"))
        .await
        .unwrap();
    assert_eq!(turn_id, "turn-1");

    let mut streamed = String::new();
    let mut saw_limit = false;
    while let Some(ev) = rx.recv().await {
        match ev {
            CodexEvent::AgentMessageDelta { delta, .. } => streamed.push_str(&delta),
            CodexEvent::ApprovalRequest(req) => {
                client
                    .respond_approval(req.rpc_id, &req.kind, ApprovalChoice::Decline)
                    .await
                    .unwrap();
            }
            CodexEvent::TurnCompleted {
                status,
                error_message,
                error_code,
                ..
            } => {
                assert_eq!(status, "failed");
                assert_eq!(error_code.as_deref(), Some("usageLimitExceeded"));
                assert!(error_message.unwrap().contains("decline"));
                saw_limit = true;
                break;
            }
            _ => {}
        }
    }

    assert_eq!(streamed, "Hello world!");
    assert!(saw_limit);

    let mcps = client.mcp_server_status_list().await.unwrap();
    assert_eq!(mcps.len(), 1);
    assert_eq!(mcps[0].name, "docs");
    assert_eq!(mcps[0].tools.len(), 1);

    client.shutdown().await;
}

#[tokio::test]
async fn mock_app_server_blocks_api_key_auth_mode() {
    let dir = tempdir().unwrap();
    let mock_js = dir.path().join("mock-apikey-server.mjs");
    std::fs::write(
        &mock_js,
        r#"
import readline from 'node:readline';
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
const send = (obj) => process.stdout.write(JSON.stringify(obj) + '\n');
rl.on('line', (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === 'initialize') {
    send({ id: msg.id, result: { codexHome: '/tmp/mock', platformFamily: 'unix', platformOs: 'linux', userAgent: 'mock/0.1' } });
  } else if (msg.method === 'account/read') {
    send({ id: msg.id, result: { account: { type: 'apiKey' }, requiresOpenaiAuth: true } });
  }
});
"#,
    )
    .unwrap();

    let (client, _) = CodexClient::spawn_command(
        std::path::Path::new("node"),
        &[mock_js.to_string_lossy().to_string()],
    )
    .await
    .unwrap();
    client.initialize().await.unwrap();
    let auth = client.account_read(false).await.unwrap();
    assert_eq!(auth, AuthStatus::ApiKeyBlocked);
    client.shutdown().await;
}
