# iOS USB — nét và mượt: kế hoạch thực thi

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Hình mirror qua dây iPhone nét hơn ở chế độ ngang và không còn khựng lúc cắm dây / xoay / đổi kích thước, chỉ bằng cách đổi số học cỡ cửa sổ và cách marshal hai callback native.

**Architecture:** Ba thay đổi cục bộ, độc lập nhau. (A) thay trần `WorkingArea × 19/20` bằng lề cố định 40 px trên đường `CalcSizeForShowiPhoneX`. (B1+B2) đổi hai handler trong `AppMainForm` từ `Invoke` chặn sang `BeginInvoke`, tính `status` đồng bộ từ `ViewRotate`, gộp trạng thái cửa sổ đang chờ thành một. (B3) bỏ điều kiện nuốt `-2` trong `AusServiceMgr`, reset mã trạng thái mỗi lần start, và cho handler cổng-trùng stop → đổi cổng → start với cap 3 lần. Không sửa DLL, không đổi `ContentPad`, không đổi protocol.

**Tech Stack:** C# 14, .NET Framework 4.7.2, x86, WinForms; P/Invoke sang `libwxaus.dll`; harness console `test/IosInteropChecks` (net472/x86, link source thật + double native).

**Spec:** [2026-11-23-ios-usb-sharp-smooth-design.md](../specs/2026-11-23-ios-usb-sharp-smooth-design.md)

## Global Constraints

- net472, `PlatformTarget=x86`, build bằng `dotnet build`; project Core: `src/Core/NETZ-Core-A6C24BF5-3690-4982-887E-11E1B159B249__48d655791143.csproj`.
- **Không** sửa file DLL/`native-core`, không đổi `UsbScreenMsg`, không đổi chữ ký native.
- **Không** động `ContentPad` / `ContentPadThis` / `FrameImageActualSize` / `FrameWindowPad`.
- **Không** đổi `RenderMode`, `H264DecodeHwMode`, callback per-frame (`GetDisplayMode`/`GetRotateAngle`/`GetRecordStatus`).
- `OnAusWindowState` **phải** trả `int` đồng bộ; native dùng ngay giá trị đó.
- Hai callback phải marshal về **cùng** control `AppMainForm` (FIFO của `BeginInvoke`).
- Thư mục này **không phải git repo**. Không có bước commit; trước khi sửa, chép bản gốc các file sẽ đụng vào `docs/superpowers/baseline/2026-11-23/` để so diff bằng mắt.
- Kiểm chứng cuối là log + chạy iPhone thật (spec: "Không có test tự động cho đường native này"). Chỉ B3 có check tự động trong harness.

## Review Focus

1. **Màn hẹp** (WorkingArea < ~800 px ngang): cửa sổ phải vẫn nhỏ hơn vùng làm việc sau khi đổi sang lề cố định — nếu `WorkingArea − 40` âm hoặc cửa sổ tràn mép thì lề cố định là sai. Test: Task 1, step 4 (đọc log `Calculated new size` sau khi đặt độ phân giải 800×600).
2. **Portrait iPhone X phải không đổi**: vẫn `512×1080` trên màn 1080p. Lệch nghĩa là phép trần đã lọt vào nhánh chiều cao. Test: Task 1, step 5.
3. **Xoay khi đang giải mã**: trạng thái cửa sổ của lần xoay cuối phải được áp, không bị gộp mất. Test: Task 2, step 5.
4. **Rút dây khi còn trạng thái cửa sổ đang chờ**: worker phải no-op chứ không ném. Test: Task 2, step 5.
5. **Trùng cổng quá 3 lần**: phải hiện panel báo lỗi và dừng, không quay vòng vô hạn và không để `ausPort` trôi khỏi dải. Test: Task 3, step 5 (code cap) + step 6 (chạy thật với cổng bị chiếm).

---

### Task 1: Nới trần ngang trên đường iPhone X

**Files:**
- Modify: `src/Core/Apowersoft/ApowerMirror/AppleMirrorForm.cs:860`
- Không đụng `MirrorForm.cs:2036`, `AndroidMirrorForm.cs:905`, `WindowMirrorForm.cs:905` — ngoài phạm vi "cắm dây iPhone", để diff tối thiểu.

**Interfaces:**
- Consumes: `DpiHelper.GetScaledValue(int, ScaleXY)` (`DpiHelper.cs:83`, trả nguyên giá trị ở 96 DPI), `enum ScaleXY { X, Y }` (`ScaleXY.cs:3`). Cả hai đã có trong namespace `Apowersoft.ApowerMirror` mà file đang dùng.
- Produces: không có API mới.

- [ ] **Step 1: Chép baseline cho cả ba file sẽ sửa**

```powershell
New-Item -ItemType Directory -Force docs/superpowers/baseline/2026-11-23 | Out-Null
Copy-Item src/Core/Apowersoft/ApowerMirror/AppleMirrorForm.cs `
          src/Core/Apowersoft/ApowerMirror/AppMainForm.cs `
          src/Core/Apowersoft/ApowerMirror/AppleMirrorContentForm.cs `
          src/Core/Apowersoft/ApowerMirror/AusLib/AusServiceMgr.cs `
          docs/superpowers/baseline/2026-11-23/
```

- [ ] **Step 2: Đổi một dòng tại `AppleMirrorForm.cs:860`**

Trong `CalcSizeForShowiPhoneX`, thay

```csharp
size.Width = size.Width * 19 / 20;
```

bằng

```csharp
size.Width = size.Width - DpiHelper.GetScaledValue(40, ScaleXY.X);
```

Không thêm hằng số, không thêm field, không comment giải thích lịch sử.

- [ ] **Step 3: Build**

Run: `dotnet build "src/Core/NETZ-Core-A6C24BF5-3690-4982-887E-11E1B159B249__48d655791143.csproj"`
Expected: `0 Error(s)`; số warning bằng lần build ngay trước khi sửa (ghi lại con số đó ở bước này).

- [ ] **Step 4: Kiểm chứng ngang bằng log**

Chạy app, cắm iPhone, xoay ngang. Trong `%APPDATA%\ProMirror\ProMirror\log\Mirror.log`, dòng `Calculated new size:` của lần xoay phải là `{Width=1880, Height=...}` trên WorkingArea 1920 (trước khi sửa là `1824`). Nếu WorkingArea khác, kỳ vọng là `WorkingArea.Width - 40`.

- [ ] **Step 5: Kiểm chứng portrait không đổi**

Xoay dọc lại. Dòng `Calculated new size:` phải vẫn là `{Width=512, Height=1080}` trên màn 1080p — bị chặn bởi chiều cao, không phải bởi trần ngang.

---

### Task 2: Bỏ chặn thread frame ở hai callback Aus

**Files:**
- Modify: `src/Core/Apowersoft/ApowerMirror/AppMainForm.cs:750-779`, thêm 3 field private cạnh đó.

**Interfaces:**
- Consumes: `ControlExtensions.SafeBeginInvokeCallback(this Control, MethodInvoker)` (`ControlExtensions.cs:32`); `AppleMirrorContentForm.ViewRotate` (`MirrorContentForm.cs:334`, `int`); `AppleMirrorContentForm.OnAusWindowStateChange(WindowStatus)` (`AppleMirrorContentForm.cs:293`); `MirrorFormsMgr.GetExistMirrorForm(ulong)` (thread-safe, `ConcurrentDictionary`).
- Produces: private fields `pendingWindowStatus` (`WindowStatus`), `pendingWindowId` (`ulong`), `windowStateQueued` (`bool`), `windowStateLock` (`object`); private method `ApplyPendingWindowState()` (no args, void). Không task nào khác dùng.

- [ ] **Step 1: `OnAusReportMsg` chuyển sang bất đồng bộ**

`AppMainForm.cs:752`: đổi `this.SafeInvokeCallback(` → `this.SafeBeginInvokeCallback(`. Thân lambda giữ nguyên.

- [ ] **Step 2: Thêm state gộp cạnh `OnAusWindowState`**

```csharp
private readonly object windowStateLock = new object();
private WindowStatus pendingWindowStatus;
private ulong pendingWindowId;
private bool windowStateQueued;
```

- [ ] **Step 3: Viết lại `OnAusWindowState` và thêm `ApplyPendingWindowState`**

```csharp
private int OnAusWindowState(WindowStatus winStatus, ulong id)
{
    if (!(MirrorFormsMgr.GetExistMirrorForm(id) is AppleMirrorForm { ContentForm: not null } appleMirrorForm))
    {
        return 0;
    }
    int status = ((appleMirrorForm.ContentForm.ViewRotate % 2 != 0) ? 1 : 0);
    lock (windowStateLock)
    {
        pendingWindowStatus = winStatus;
        pendingWindowId = id;
        if (!windowStateQueued)
        {
            windowStateQueued = true;
            this.SafeBeginInvokeCallback(ApplyPendingWindowState);
        }
    }
    return status;
}

private void ApplyPendingWindowState()
{
    WindowStatus winStatus;
    ulong id;
    lock (windowStateLock)
    {
        winStatus = pendingWindowStatus;
        id = pendingWindowId;
        windowStateQueued = false;
    }
    if (MirrorFormsMgr.GetExistMirrorForm(id) is AppleMirrorForm { ContentForm: not null } appleMirrorForm)
    {
        appleMirrorForm.ContentForm.OnAusWindowStateChange(winStatus);
    }
}
```

Điểm bắt buộc: cờ `windowStateQueued` chỉ hạ **sau** khi đã đọc state trong lock (nếu hạ trước, một lần ghi chen giữa sẽ mất); `ViewRotate` đọc trên thread native (int thuần, giống `viewRotate` field hiện tại). Không đổi control đích, không dời `IsAusStartMirror` / `Mirroring`.

- [ ] **Step 4: Build + harness**

Run: `dotnet build "src/Core/NETZ-Core-A6C24BF5-3690-4982-887E-11E1B159B249__48d655791143.csproj"`
Expected: `0 Error(s)`.
Run: `dotnet build test/IosInteropChecks; test/IosInteropChecks/bin/Debug/net472/IosInteropChecks.exe`
Expected: mọi dòng `PASS`, exit code 0.

- [ ] **Step 5: Kiểm chứng mượt + không mất trạng thái**

Chạy app, mirror iPhone, xoay 6 lần liên tiếp rồi giữ nguyên. Kiểm:
- không có khựng rõ khi xoay (so cảm giác với bản baseline);
- `Mirror.log`: mỗi lần đổi hướng vẫn có đúng một cặp `Calculating for show size:` và một `Calculated new size:`; **dòng cuối cùng** khớp hướng máy thật (không bị gộp mất lần xoay chót);
- rút dây trong lúc đang xoay: `Mirror.log` và `DebugLogger` không có exception mới, app không treo.

---

### Task 3: Port retry chạy đúng, có cap

**Files:**
- Modify: `src/Core/Apowersoft/ApowerMirror/AusLib/AusServiceMgr.cs:155-158` (bỏ điều kiện nuốt), `:90-95` (reset mã khi start).
- Modify: `src/Core/Apowersoft/ApowerMirror/AppleMirrorContentForm.cs:257-262` (handler cổng trùng), `:267-269` (reset khi thành công), thêm field `ausPortRetry` cạnh `:43`.
- Test: `test/IosInteropChecks/Program.cs` (thêm một check vào mảng `Main`, cạnh `UsbLifecycle`).

**Interfaces:**
- Consumes: `AusServiceMgr.ReportMsgEventHandle` (`ReportMsgDelagate(STATE_CODE, ulong)`), `AusServiceMgr.StartAusService()`, `AusServiceMgr.StopAusService()`, `AusServiceMgr.SetAusPort(int)`, `STATE_CODE.ERROR_PORT_ALREADY_BIND = -2`, `STATE_CODE.PROGRESS_PERCENT_100 = 10`.
- Produces: `AppleMirrorContentForm.ausPortRetry` (`int`, private); ngữ nghĩa mới của `AusServiceMgr.ausStateCode`: reset về `0` mỗi lần `StartAusService()`.

- [ ] **Step 1: Viết check thất bại trong harness**

Trong `Program.cs`, thêm method cạnh `UsbLifecycle`:

```csharp
static void UsbPortConflictReported()
{
    AusServiceMgr.IsAcceptAusReportMsg = true;
    int fired = 0; STATE_CODE last = 0;
    AusServiceMgr.ReportMsgDelagate handler = (c, id) => { fired++; last = c; };
    AusServiceMgr.ReportMsgEventHandle += handler;
    var cb = typeof(AusServiceMgr).GetMethod("OnCallBackReportMsg", BindingFlags.Static | BindingFlags.NonPublic);
    try
    {
        AusServiceMgr.StartAusService();
        cb.Invoke(null, new object[] { (int)STATE_CODE.ERROR_PORT_ALREADY_BIND });
        Assert(fired == 1 && last == STATE_CODE.ERROR_PORT_ALREADY_BIND, "a port conflict must reach the app");
        cb.Invoke(null, new object[] { (int)STATE_CODE.ERROR_PORT_ALREADY_BIND });
        Assert(fired == 1, "an unchanged repeated code must not refire");
        AusServiceMgr.StartAusService();
        cb.Invoke(null, new object[] { (int)STATE_CODE.ERROR_PORT_ALREADY_BIND });
        Assert(fired == 2, "a new start must re-arm the conflict code");
    }
    finally { AusServiceMgr.ReportMsgEventHandle -= handler; }
}
```

Thêm `UsbPortConflictReported` vào mảng `new Action[] { ... }` trong `Main`.

- [ ] **Step 2: Chạy để thấy fail**

Run: `dotnet build test/IosInteropChecks; test/IosInteropChecks/bin/Debug/net472/IosInteropChecks.exe`
Expected: `FAIL UsbPortConflictReported: a port conflict must reach the app`.

- [ ] **Step 3: Sửa `AusServiceMgr`**

Xoá hẳn khối `:155-158`:

```csharp
if (sTATE_CODE == STATE_CODE.ERROR_PORT_ALREADY_BIND && ausStateCode == 0)
{
    return 0;
}
```

Trong `StartAusService()`, đặt `ausStateCode = 0;` ngay đầu thân `try`, trước `return AusLib.startUsbScreen();` — mỗi lần start là một lượt thử mới nên mã cũ không được chặn mã mới.

- [ ] **Step 4: Chạy lại để thấy pass**

Run: `dotnet build test/IosInteropChecks; test/IosInteropChecks/bin/Debug/net472/IosInteropChecks.exe`
Expected: `PASS UsbPortConflictReported`, toàn bộ dòng `PASS`, exit code 0.

- [ ] **Step 5: Sửa handler cổng trùng trong `AppleMirrorContentForm`**

Thêm field cạnh `private int ausPort = 27019;`:

```csharp
private int ausPortRetry;
```

Thay case `ERROR_PORT_ALREADY_BIND` (`:257-262`) bằng:

```csharp
case STATE_CODE.ERROR_PORT_ALREADY_BIND:
    BehaviorData.AddEventV2("Error_Connect_Condition_Record", new Dictionary<string, string> { { "portOccupied", "1" } });
    if (++ausPortRetry > 3)
    {
        ShowPanel(PanelIndex.AusBasePanel, 7);
        OnAusConnectFailed();
        break;
    }
    AusServiceMgr.StopAusService();
    ausPort++;
    AusServiceMgr.SetAusPort(ausPort);
    AusServiceMgr.StartAusService();
    break;
```

Trong case `PROGRESS_PERCENT_100` (`:267-269`), thêm sau `Mirroring = true;`:

```csharp
ausPortRetry = 0;
ausPort = 27019;
```

- [ ] **Step 6: Build + kiểm chứng chiếm cổng**

Run: `dotnet build "src/Core/NETZ-Core-A6C24BF5-3690-4982-887E-11E1B159B249__48d655791143.csproj"`
Expected: `0 Error(s)`.

Thủ công: mở PowerShell giữ cổng 27019 (`$l=[System.Net.Sockets.TcpListener]::new([ipaddress]::Loopback,27019); $l.Start(); Read-Host`), rồi cắm iPhone. Kỳ vọng: `Mirror.log` có `Current apple AusConnect callback code is -2` lặp lại tối đa 3 lần, các lần sau dùng cổng 27020/27021/27022 (thấy trong log native `Apowersoft.Auslib.Svr.log`), hết 3 lần thì hiện panel lỗi và dừng. Sau khi nhả cổng và mirror thành công, lần kết nối kế tiếp quay lại 27019.

---

## Không làm

- Không giảm `ContentPad`, không đổi `IsFullScreenPhone`, không PerMonitorV2, không chặn phép nhân DPI.
- Không thêm debounce resize managed (native đã throttle WM_SIZE 300 đơn vị, vòng render 100 đơn vị).
- Không hysteresis cho `ReOpen`, không patch DLL.
- Không thêm test cho Task 1 và Task 2 — đường `Screen`/`Handle`/WinForms form không dựng được trong harness không có UI; kiểm chứng là log + chạy thật (spec, mục "Còn lại cho builder").
