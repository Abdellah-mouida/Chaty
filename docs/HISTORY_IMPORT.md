# History Import & Continuation

## Importing Official ChatGPT Exports
1. Export your data from ChatGPT (ZIP containing `conversations.json`).
2. Run `chaty import ~/Downloads/chatgpt-export.zip` or use `Ctrl+K → Import ChatGPT Export`.
3. Chaty validates archive size (`<= 512 MiB` default), rejects `..` traversal and symlinks, bounds decompressed bytes, walks `current_node` parent chains to preserve active branch order and timestamps, and stores conversations in SQLite under `source = 'imported'`.

## Continuing an Imported Conversation
Imported conversations are **read-only** and are never claimed to sync with chatgpt.com.
To continue one:
1. Open the imported conversation.
2. Run `Ctrl+K → Continue Imported Conversation in New Thread`.
3. Toggle which messages to include and inspect the bounded preview.
4. Confirm to create a **new** Codex thread (`[Continued] <title>`), linked to the imported source ID.
