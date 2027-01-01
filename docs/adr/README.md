# Architecture Decision Records

Technical decisions that shape turnout, in the order they were made. Format: Context / Decision / Consequences. A superseded ADR is never deleted - its status changes and it points to the successor.

| # | Title | Status |
| --- | --- | --- |
| [0001](0001-rust.md) | Rust as the implementation language | accepted |
| [0002](0002-cookie-jar-gateway.md) | Dev gateway keeps a cookie jar per app+server | accepted; its semantics made whole in [0023](0023-the-jar-keeps-cookies-as-a-browser-does.md) |
| [0003](0003-os-keyring.md) | Secrets live in the OS keyring | accepted |
| [0004](0004-no-env-file-fallback.md) | No env-file generation fallback | accepted |
| [0005](0005-no-legacy-import.md) | No import from the predecessor tool | accepted |
| [0006](0006-starlight-diataxis-docs.md) | Docs: Astro Starlight structured by Diátaxis | accepted |
| [0007](0007-json-catalogs.md) | Catalogs as one JSON file per entity kind | accepted |
| [0008](0008-state-file-over-ipc.md) | Bindings travel through the state file, not IPC | accepted; cookies use the channel of [0021](0021-a-control-channel-for-the-gateway.md) |
| [0009](0009-trusted-publishing.md) | Registry publishing via OIDC trusted publishing | accepted |
| [0010](0010-entity-split.md) | Servers, credentials and paths as three entities | accepted |
| [0011](0011-russh-transport.md) | SSH on russh, and one TLS stack (rustls) | accepted |
| [0012](0012-alias-as-a-link.md) | The short alias is a link, not a second binary | accepted |
| [0013](0013-named-builds.md) | A deploy target is a named entity, not a field on the server | accepted |
| [0014](0014-key-setup-is-its-own-command.md) | Key setup is its own command, switching the credential last | accepted |
| [0015](0015-the-wizard-is-a-list-of-fields.md) | The app wizard is a list of fields, not a run of prompts | accepted |
| [0016](0016-turnout-assigns-the-gateway-port.md) | turnout assigns the gateway port, and assigns it early | accepted |
| [0017](0017-jobs-are-captured-not-passed-through.md) | A job's output is captured, not passed through | accepted |
| [0018](0018-a-registry-of-jobs.md) | A registry of jobs, one file per job, known by pid and birth | accepted |
| [0019](0019-a-background-job-reports-once.md) | A background job reports once, keeps its failure, and can be the default | accepted |
| [0020](0020-json-is-a-view-not-the-storage.md) | JSON output is a view, not the storage | accepted |
| [0021](0021-a-control-channel-for-the-gateway.md) | A token-guarded control channel for the gateway | accepted |
| [0022](0022-the-doctor-looks-and-repairs-only-what-it-owns.md) | The doctor looks, and repairs only what turnout owns | accepted |
| [0023](0023-the-jar-keeps-cookies-as-a-browser-does.md) | The jar keeps cookies as a browser does, and can ask whether they still work | accepted |
| [0024](0024-a-checked-deploy-rolls-itself-back.md) | A checked deploy rolls itself back | accepted |
| [0025](0025-a-restart-outlives-its-connection.md) | A restart outlives the connection that started it | accepted |
| [0026](0026-a-diff-asks-the-files-not-a-manifest.md) | A diff asks the files, not a manifest | accepted |
| [0027](0027-a-deploy-is-recorded-and-its-build-kept.md) | A deploy is recorded, and its build is kept for a rollback | accepted |
| [0028](0028-a-stand-keeps-a-number-of-backups.md) | A stand keeps a number of backups | accepted |
| [0029](0029-a-windows-server-is-proven-on-a-real-one.md) | A Windows server is proven on a real one | accepted |
| [0030](0030-json-owns-stdout.md) | JSON owns stdout | accepted |
| [0031](0031-dependabot-is-off.md) | Dependabot is off on purpose | accepted |
| [0032](0032-every-release-leaves-its-export-behind.md) | Every release leaves its export behind | accepted |
| [0033](0033-host-keys-are-checked-against-known-hosts.md) | Host keys are checked against OpenSSH's known_hosts | accepted |
| [0034](0034-a-tunnel-is-a-job-on-turnouts-own-ssh.md) | A tunnel is a job on turnout's own SSH | accepted |
| [0035](0035-an-apps-variables-are-kept-per-stand.md) | An app's variables are kept per stand, and reach it by one road | accepted |
| [0036](0036-a-key-is-rotated-everywhere-old-one-last.md) | A key is rotated on every server at once, the old one removed last | accepted |
| [0037](0037-a-deploy-sends-what-the-stand-lacks.md) | A deploy sends what the stand does not have, and nothing else | accepted |
| [0038](0038-a-copy-tops-up-a-folder-and-removes-nothing.md) | A copy tops up a folder, removes nothing, and hands what it wrote to the folder's group | accepted |
| [0039](0039-a-watch-looks-and-deploys-whole-builds.md) | A watch looks at the files, and deploys a change once it has settled | accepted |
| [0040](0040-the-gateway-logs-a-line-and-holds-the-rest.md) | The gateway logs a line per request, and holds the rest in memory | accepted |
| [0041](0041-an-assistant-reads-turnout-over-mcp.md) | An assistant reads turnout over MCP, and only reads | accepted |
| [0042](0042-a-project-describes-itself-and-is-read-not-copied.md) | A project describes itself in turnout.json, and the file is read, not copied | accepted |
| [0043](0043-a-build-type-is-a-build-command-and-a-target-ships-one.md) | A build type is a `build-TYPE` command, and a target ships one | accepted |
| [0044](0044-a-template-is-a-starting-point-copied-once.md) | A template is a starting point, written in turnout.json's words and copied once | accepted |
| [0045](0045-a-group-is-deployed-to-a-profile-as-one.md) | A profile is the end of a target's name, and a group goes to one as a whole | accepted |
| [0046](0046-a-deploy-is-on-record-from-its-first-write.md) | A deploy is on record from its first write, and a group goes back as it went | accepted |
| [0047](0047-a-path-of-an-app-may-go-to-another-stand.md) | A path of an app may go to another stand, until it is told otherwise | accepted |
| [0048](0048-one-archive-for-every-linux.md) | One archive for every Linux, and what does not start takes nothing's place | accepted |
| [0049](0049-a-restart-leaves-the-session-on-windows-too.md) | A restart leaves the session on a Windows server too, by the way out OpenSSH leaves open | accepted |
| [0050](0050-powershell-passes-turnouts-commands-on.md) | PowerShell passes turnout's commands on, and reads the user's | accepted |
| [0051](0051-a-stands-data-is-copied-before-a-deploy-writes.md) | A stand's data is copied before a deploy writes, and goes back only when asked | accepted |
| [0052](0052-a-variable-can-stay-in-sefy.md) | A variable of an app can stay in sefy, and turnout keeps only its place | accepted |
