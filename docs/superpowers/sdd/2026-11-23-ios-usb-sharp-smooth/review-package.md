# Review package — plan docs/superpowers/plans/2026-11-23-ios-usb-sharp-smooth.md

Not a git repo: range replaced by diff -u against docs/superpowers/baseline/2026-11-23/ (pre-edit copies of all four touched files).

Files changed: src/Core/Apowersoft/ApowerMirror/AppleMirrorForm.cs, AppMainForm.cs, AppleMirrorContentForm.cs, AusLib/AusServiceMgr.cs, and test/IosInteropChecks/Program.cs (new check, no baseline copy).

## diff — AppleMirrorForm.cs

```diff
--- docs/superpowers/baseline/2026-11-23/AppleMirrorForm.cs	2026-11-23 17:59:52.263172100 +0700
+++ src/Core/Apowersoft/ApowerMirror/AppleMirrorForm.cs	2026-11-23 18:00:58.850957900 +0700
@@ -857,7 +857,7 @@
 			return WinDefaultSize;
 		}
 		Size size = Screen.FromHandle(Handle).WorkingArea.Size;
-		size.Width = size.Width * 19 / 20;
+		size.Width = size.Width - DpiHelper.GetScaledValue(40, ScaleXY.X);
 		size.Height = size.Height;
 		if (specifiedMaxSize.Width > 0 && specifiedMaxSize.Width < size.Width)
 		{
```

## diff — AppMainForm.cs

```diff
--- docs/superpowers/baseline/2026-11-23/AppMainForm.cs	2026-11-23 17:59:52.336170000 +0700
+++ src/Core/Apowersoft/ApowerMirror/AppMainForm.cs	2026-11-23 18:15:27.046711400 +0700
@@ -749,7 +749,7 @@
 
 	private void OnAusReportMsg(STATE_CODE code, ulong id)
 	{
-		this.SafeInvokeCallback(() =>
+		this.SafeBeginInvokeCallback(() =>
 		{
 			MirrorForm mirrorForm = MirrorFormsMgr.GetExistMirrorForm(id);
 			if (mirrorForm == null)
@@ -766,18 +766,50 @@
 
 	private int OnAusWindowState(WindowStatus winStatus, ulong id)
 	{
-		int status = 0;
-		this.SafeInvokeCallback(() =>
+		if (!(MirrorFormsMgr.GetExistMirrorForm(id) is AppleMirrorForm { ContentForm: not null } appleMirrorForm))
 		{
-			if (MirrorFormsMgr.GetExistMirrorForm(id) is AppleMirrorForm { ContentForm: not null } appleMirrorForm)
-			{
-				appleMirrorForm.ContentForm.OnAusWindowStateChange(winStatus);
-				status = ((appleMirrorForm.ContentForm.ViewRotate % 2 != 0) ? 1 : 0);
-			}
-		});
+			return 0;
+		}
+		int status = ((appleMirrorForm.ContentForm.ViewRotate % 2 != 0) ? 1 : 0);
+		bool post;
+		lock (windowStateLock)
+		{
+			pendingWindowStatus = winStatus;
+			pendingWindowId = id;
+			post = !windowStateQueued;
+			windowStateQueued = true;
+		}
+		if (post)
+		{
+			this.SafeBeginInvokeCallback(ApplyPendingWindowState);
+		}
 		return status;
 	}
 
+	private void ApplyPendingWindowState()
+	{
+		WindowStatus winStatus;
+		ulong id;
+		lock (windowStateLock)
+		{
+			winStatus = pendingWindowStatus;
+			id = pendingWindowId;
+			windowStateQueued = false;
+		}
+		if (MirrorFormsMgr.GetExistMirrorForm(id) is AppleMirrorForm { ContentForm: not null } appleMirrorForm)
+		{
+			appleMirrorForm.ContentForm.OnAusWindowStateChange(winStatus);
+		}
+	}
+
+	private readonly object windowStateLock = new object();
+
+	private WindowStatus pendingWindowStatus;
+
+	private ulong pendingWindowId;
+
+	private bool windowStateQueued;
+
 	private IntPtr OnGetRenderWindowHandle(string sendType, string reviceType)
 	{
 		IntPtr winIntPtr = IntPtr.Zero;
```

## diff — AppleMirrorContentForm.cs

```diff
--- docs/superpowers/baseline/2026-11-23/AppleMirrorContentForm.cs	2026-11-23 17:59:52.410722600 +0700
+++ src/Core/Apowersoft/ApowerMirror/AppleMirrorContentForm.cs	2026-11-23 18:16:13.346002700 +0700
@@ -42,6 +42,8 @@
 
 	private int ausPort = 27019;
 
+	private int ausPortRetry;
+
 	private int screenRotation;
 
 	private bool firstImageGot;
@@ -256,6 +258,13 @@
 			break;
 		case STATE_CODE.ERROR_PORT_ALREADY_BIND:
 			BehaviorData.AddEventV2("Error_Connect_Condition_Record", new Dictionary<string, string> { { "portOccupied", "1" } });
+			if (++ausPortRetry > 3)
+			{
+				ShowPanel(PanelIndex.AusBasePanel, 7);
+				OnAusConnectFailed();
+				break;
+			}
+			AusServiceMgr.StopAusService();
 			ausPort++;
 			AusServiceMgr.SetAusPort(ausPort);
 			AusServiceMgr.StartAusService();
@@ -267,6 +276,8 @@
 		case STATE_CODE.PROGRESS_PERCENT_100:
 			IsAusStartMirror = true;
 			Mirroring = true;
+			ausPortRetry = 0;
+			ausPort = 27019;
 			BehaviorData.AddEventV2("DeviceConnectedType", new Dictionary<string, string> { 
 			{
 				"type",
```

## diff — AusLib/AusServiceMgr.cs

```diff
--- docs/superpowers/baseline/2026-11-23/AusServiceMgr.cs	2026-11-23 17:59:52.481293800 +0700
+++ src/Core/Apowersoft/ApowerMirror/AusLib/AusServiceMgr.cs	2026-11-23 18:11:07.066835700 +0700
@@ -91,6 +91,7 @@
 	{
 		try
 		{
+			ausStateCode = 0;
 			return AusLib.startUsbScreen();
 		}
 		catch (Exception ex)
@@ -152,10 +153,6 @@
 				return 0;
 			}
 			STATE_CODE sTATE_CODE = (STATE_CODE)Enum.Parse(typeof(STATE_CODE), typeof(STATE_CODE).GetEnumName(code));
-			if (sTATE_CODE == STATE_CODE.ERROR_PORT_ALREADY_BIND && ausStateCode == 0)
-			{
-				return 0;
-			}
 			if (sTATE_CODE != ausStateCode)
 			{
 				ausStateCode = sTATE_CODE;
```

