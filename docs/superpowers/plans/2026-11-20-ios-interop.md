# iOS interop implementation plan

Goal: stabilize existing iOS USB/AirPlay calls with small changes, retaining original DLLs, protocols, public entry points and quality settings.

Design: restore the original USB init/setLog/start sequence and register UI callbacks first. Serialize AirPlay start/stop using a task chain, coalesce duplicate requests, preserve the successful port, and stop retrying errors a port change cannot fix. Catch application callback exceptions before they cross the native boundary. No new production dependency or replacement engine.

Scope: AirPlayServiceMgr.cs, AusServiceMgr.cs, the USB startup block in AppMainForm.cs. Add a standalone console check linking the real manager sources against test-only native-call doubles; no production injection layer.

- [x] Write and run failing checks for duplicate AirPlay starts, queued stop, port selection/retry, callback failure, USB initialization/errors and one trust query per callback.
- [x] Change only those manager paths and the USB caller; rerun checks.
- [x] Build Core and inspect the diff against the saved baseline. Leave hardware/long-run verification explicitly pending.

Constraints: net472/x86 production; preserve native ABI/structs and binary files. No Git repository exists here, so original touched files are saved outside the workspace before edits. Do not deploy into native-core or installer/app.

Verification: 6 initial failures reproduced before edits. Final console checks cover 9 groups, passed 10 consecutive runs, including a Bonjour retry requested from the result callback and native stop failure. Core builds with 0 errors and the same 201 warnings as baseline. A separate x86 process loaded the rebuilt Core and real libwxaus.dll, successfully invoked InitAusService (initUsbScreen/setLog) and StopAusService; no USB capture was started. Native-core binary hashes are unchanged.

Pending: real iPhone USB/AirPlay streaming, audio sync, reconnection under hardware/network failure and long-running sessions. No FPS or latency improvement claimed. New application output: src/Core/bin/Debug/net472/ProMirror.exe; existing packaged executables and installer remain unchanged.
