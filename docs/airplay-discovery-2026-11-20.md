# AirPlay discovery stability — 1.0.1 unchanged

Scope: small fixes in three existing files. Native DLLs, service architecture, public entry points, protocol, ports and quality settings retained. User reports intermittent discovery failures on another machine; exact triggering conditions remain unknown.

## Evidence and changes

- `AirPlayLib.cs`: old resolver hook accepted any address outside three prefixes. Actual previous native log selected WSL's `172.23.144.1`. It now prefers a returned IPv4 address belonging to an active Ethernet/Wi-Fi adapter with an IPv4 gateway. If no matching candidate exists, resolver order is retained; remote DNS and non-IPv4 host entries are not reordered. This is a preference, not a guarantee of correct routing on every multi-adapter network.
- Same file: ARP fallback now respects caller buffer capacity and null output pointers after a failed API call. A local-IP fallback uses that adapter's MAC; remote ARP failures remain failures instead of returning an unrelated local MAC. Successful native results remain unchanged.
- `BonjourServiceMonitor.cs`: repeated Start registers one polling callback. Polling and Stop are synchronized, preventing an in-flight poll from re-enabling a stopped timer. Subscriber exceptions are isolated so another service's recovery notification can still run. Poll interval stays one second.
- `ServiceHelper.cs`: existing startup helper waits for StartPending/StopPending instead of starting a transitioning service again; service-control handle is disposed. Existing five-second wait timeout and error reporting retained for each wait.

No automatic AirPlay restart after arbitrary network changes or Bonjour daemon restarts was added. That could interrupt an active session; the exact failure needs logs before changing recovery behavior. Existing success paths unsubscribe some Bonjour observers; recovery after a later daemon restart remains a known limitation.

## Verification

Before fixes, 4 monitor/service checks and 8 network-hook checks failed against the saved baseline. After fixes: 14 lifecycle/service/decoder groups passed in 5 consecutive runs; 9 network-hook checks passed against the real Release assembly. Timer-policy and 1 MiB pinned-buffer checks also passed. Service-state transitions are simulated at the OS boundary; actual helper and monitor sources are linked into the test executable.

Release build: 0 errors, 201 existing warnings. Local live test launched the staged app, used Apple's installed `dns-sd.exe` to browse `_airplay._tcp` and `_raop._tcp`, and resolved `ProMirror[DUWN]._airplay._tcp.local.` to port 46666. Both service types appeared on Wi-Fi interface 12. Native log selected `192.168.2.7`; TCP listeners 46666, 36000 and 36001 were present. App closed normally with exit 0. This verifies local advertisement/resolution, not discovery from an external iPhone or another router.

```powershell
dotnet build test\IosInteropChecks\IosInteropChecks.csproj --no-restore
& test\IosInteropChecks\bin\Debug\net472\IosInteropChecks.exe
& test\IosInteropChecks\bin\Debug\net472\IosInteropChecks.exe --network-hooks 'D:\App\ProMirror\src\Core\bin\Release\net472\ProMirror.exe'
```

Saved baseline and local DNS-SD outputs: `C:\Users\Duwn\AppData\Local\Temp\promirror-airplay-discovery-8a9739d0e23c4502a9b1283fee0e7c4f`.

Remaining checks: affected PC, iPhone discovery, Wi-Fi changes, sleep/resume, rapid Bonjour restart, VPN and gatewayless LAN combinations. Multicast filtering, client isolation, separate subnets, security products, missing/damaged Bonjour installations and missing native runtimes cannot be ruled out by this local test. The legacy `fix_network_and_firewall.bat` also contains obsolete E: paths; it was not run or changed.

## Sources consulted

- [Apple: Use AirPlay](https://support.apple.com/guide/deployment/use-airplay-dep9151c4ace/web): Bonjour discovery uses multicast; networks advertising AirPlay should advertise both `_airplay._tcp` and `_raop._tcp`. Peer-to-peer Apple TV behavior does not establish this Windows receiver's capabilities.
- [Apple: AirPlay troubleshooting](https://support.apple.com/en-us/102587).
- [Apple: Registering a Service](https://developer.apple.com/library/archive/documentation/Networking/Conceptual/dns_discovery_api/Articles/registering.html): registration completion/errors, interface selection and daemon connection lifetime.
- [RFC 6762](https://www.rfc-editor.org/rfc/rfc6762.txt): mDNS link-local discovery and UDP 5353.
- [Microsoft: Timer.Stop](https://learn.microsoft.com/en-us/dotnet/api/system.timers.timer.stop?view=netframework-4.7.2): queued Elapsed callbacks may run after Stop.
- [Microsoft: SendARP](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-sendarp): destination MAC semantics and input/output buffer-length contract.
- [Microsoft: WaitForStatus](https://learn.microsoft.com/en-us/dotnet/api/system.serviceprocess.servicecontroller.waitforstatus?view=netframework-4.7.2): bounded service-state waiting.
- [Microsoft: NetworkAvailabilityChanged](https://learn.microsoft.com/en-us/dotnet/api/system.net.networkinformation.networkchange.networkavailabilitychanged?view=netframework-4.7.2): means at least one suitable interface is up; does not cover every IP/interface change.
