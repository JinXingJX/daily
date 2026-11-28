# Daily native extension SDK

Build a WebAssembly component for the [Daily WIT world](wit/extension.wit). Package it next to a standard Daily `plugin.json` with a relative `.wasm` entry. Select that manifest in the GPUI client's plugin directory.

The component receives JSON events via `dispatch`. State required across calls belongs in Daily host storage.

| Event | Fields |
| --- | --- |
| `activate` | `kind` |
| `open_view` | `kind`, `viewId` |
| `action` | `kind`, `viewId`, `id` |
| `task` | `kind`, `claim` |

A view response is a JSON object with an optional `title` and an `elements` array. Text elements have `kind: "text"` and `text`. Buttons have `kind: "button"`, an `id`, and a `label`. For example:

```json
{"title":"Example","elements":[{"kind":"text","text":"Ready"},{"kind":"button","id":"refresh","label":"Refresh"}]}
```

The `host-api.call` import receives a Daily host method and its JSON payload. Daily binds the call to the installed plugin's identity. The component receives no WASI filesystem, network, process, or environment imports.

Declare background job kinds in `contributes.taskKinds` and agent tools in `contributes.tools`. The workspace sidecar calls `activate`, makes declared tools available, and claims queued work. Return a task outcome with `status` and optional `result` or `error`. The sidecar records it using the claim lease. Use an idempotent activation handler because it can run on workspace startup and when your view opens.

Compile the included component using [wasm-tools](https://github.com/bytecodealliance/wasm-tools):

```sh
wasm-tools parse examples/native-plugin/extension.wat -o examples/native-plugin/.daily-plugin/extension.wasm
```

Install [the example manifest](../../examples/native-plugin/.daily-plugin/plugin.json) from the native client's plugin directory.
