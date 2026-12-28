# AirPlay background frame timing — version stays 1.0.1

User clarified measured FPS is near 60, with slight visible unevenness and a reported drop when another window covers the app. No current iPhone session was available for measurement.

Original native architecture retained. `WXMedia.dll` requests `timeBeginPeriod(1)` during initialization; native AirPlay queue polling uses `Sleep` through `WXSleepMs`. Windows 11 may ignore a window-owning process's timer-resolution request when fully occluded, minimized, invisible and non-audible. This is a relevant mechanism, not proof that partial occlusion caused the user's observation.

`AirPlayNativeFix.PreserveTimerResolution` disables only `PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION` (0x4), preserving other process power flags. Applied once at startup. Older/unsupported systems return false without preventing startup. No new timer requests, process priority changes, decoder defaults, native binary patches or version changes.

Controlled check on Windows 11 build 26200, x86 Release assembly: forcing timer suppression made `Sleep(1)` average 15.541 ms over 128 waits; calling the production method reduced it to 1.976 ms. This measures timer wakeups, not delivered AirPlay FPS. Check also verifies execution-throttling flags remain unchanged, repeated calls succeed, and restores test-process policy and timer request afterward.

Run:

```powershell
dotnet build test\IosInteropChecks\IosInteropChecks.csproj --no-restore
& test\IosInteropChecks\bin\Debug\net472\IosInteropChecks.exe --timer-policy 'D:\App\ProMirror\src\Core\bin\Release\net472\ProMirror.exe'
```

Release build: 0 errors, 201 existing warnings. All 10 lifecycle/decoder check groups and native pinned-buffer check passed. Staged app opened and closed normally; startup log confirmed timer policy true and AirPlay service success.

Remaining validation: compare foreground and covered-window frame intervals during an actual iPhone AirPlay session with moving content, including live capture. Near-60 average FPS alone does not prove even frame spacing. Honoring native timer requests while hidden can increase background power use.

Reference: https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-setprocessinformation
