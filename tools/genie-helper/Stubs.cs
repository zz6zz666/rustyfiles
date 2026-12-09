// The MacDock app classes Genie.cs and GenieGpu.cs touch, cut down to what the experimental helper needs.
// Nothing here draws: the window's dock icon is asked from the running rustyfiles dock over a window message
// (GenieQuery), everything MacDock's own dock and settings did is off.
using System;
using System.Collections.Generic;
using System.Drawing;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;

namespace MacDock
{
    // MacDock reads its own settings here. The helper has no settings file: the three the effect uses come from the
    // environment (RUSTYFILES_GENIE_STYLE = genie|scale|fade, RUSTYFILES_GENIE_SPEED = slow|normal|fast|veryfast,
    // RUSTYFILES_GENIE_GPU = 0|1), and the "anim-suppressed" marker is a file in %TEMP%, so a killed helper can put
    // Windows' own animation back at its next start (MacDock keeps the same marker in its config).
    static class SetCfg
    {
        static readonly Dictionary<string, bool> flags = new Dictionary<string, bool>();
        static string Marker { get { return Path.Combine(Path.GetTempPath(), "rustyfiles-genie-anim-suppressed"); } }

        public static bool GetBool(string key, bool def)
        {
            if (key == "genie") return true;
            if (key == "anim-suppressed") return File.Exists(Marker);
            if (key == "gpu-render")
            {
                string g = Environment.GetEnvironmentVariable("RUSTYFILES_GENIE_GPU");
                if (g == "0") return false;
                if (g == "1") return true;
                return def;
            }
            bool v;
            return flags.TryGetValue(key, out v) ? v : def;
        }
        public static void SetBool(string key, bool value)
        {
            if (key == "anim-suppressed")
            {
                try
                {
                    if (value) File.WriteAllText(Marker, "1");
                    else if (File.Exists(Marker)) File.Delete(Marker);
                }
                catch { }
                return;
            }
            flags[key] = value;
        }
        public static string Get(string key, string def) { return def; }
        public static string Get(string key)
        {
            if (key == "genie-style") return Environment.GetEnvironmentVariable("RUSTYFILES_GENIE_STYLE");
            if (key == "genie-speed") return Environment.GetEnvironmentVariable("RUSTYFILES_GENIE_SPEED");
            return null;
        }
    }

    static class Fullscreen { public static bool Active { get { return false; } } }
    static class StageManager { public static bool Owns(IntPtr hwnd) { return false; } }

    static class MinimizedDock
    {
        public static bool On { get { return false; } }
        public static void Capture(IntPtr hwnd) { }
        public static void Use(IntPtr hwnd, IntPtr bits, int w, int h) { }
    }

    // Genie.Zoom (MacDock's own windows growing) casts Control.FromHandle(...) to these; they only have to exist as
    // Control types with a ZoomDone, the casts never match a rustyfiles window.
    sealed class SettingsForm : System.Windows.Forms.Control
    {
        public static IntPtr Window { get { return IntPtr.Zero; } }
        public void ZoomDone() { }
    }
    sealed class TaskMgr : System.Windows.Forms.Control
    {
        public static IntPtr WindowHandle { get { return IntPtr.Zero; } }
        public void ZoomDone() { }
    }
    sealed class MacWindow : System.Windows.Forms.Control
    {
        public static bool IsOne(IntPtr hwnd) { return false; }
        public void ZoomDone() { }
    }
    static class Tokens { public const float PopFrom = 0.95f; }
    static class Motion
    {
        public static float Scale { get { return 1.0f; } }
        public static bool Reduced { get { return false; } }
    }

    // Where the running rustyfiles dock answers. It owns a hidden window of this class and the message below:
    //   WmQuery, wParam = the window, lParam 0: its icon centre packed in the result (x high, y low);
    //   lParam 1: the dock island window on that window's monitor.
    static class GenieQuery
    {
        public const string ClassName = "RustyfilesGenieQueryWnd";
        static readonly uint WmQuery = Native.RegisterWindowMessage("RustyfilesGenieQuery");
        static IntPtr target;
        static int tried;

        public static IntPtr QueryHandle()
        {
            if (target != IntPtr.Zero && Native.IsWindow(target)) return target;
            int now = Environment.TickCount;
            if (unchecked(now - tried) < 500) return IntPtr.Zero;
            tried = now;
            target = Native.FindWindow(ClassName, null);
            if (target != IntPtr.Zero) Program.Log("query window found");
            return target;
        }

        static IntPtr Ask(IntPtr hwnd, IntPtr what)
        {
            IntPtr q = QueryHandle();
            if (q == IntPtr.Zero) return IntPtr.Zero;
            IntPtr answer;
            if (Native.SendMessageTimeout(q, WmQuery, hwnd, what, Native.SMTO_ABORTIFHUNG, 250, out answer) == IntPtr.Zero) return IntPtr.Zero;
            return answer;
        }

        public static Point Anchor(IntPtr hwnd)
        {
            IntPtr r = Ask(hwnd, IntPtr.Zero);
            long v = r.ToInt64();
            int x = (int)(v >> 32);
            int y = (int)(uint)(v & 0xffffffff);
            if (x == 0 && y == 0) return Point.Empty;
            return new Point(x, y);
        }

        public static IntPtr Dock(IntPtr hwnd) { return Ask(hwnd, new IntPtr(1)); }
    }

    // MacDock's DockForm, cut to the calls Genie.cs makes: no tiles, no rebuild, and the icon centre and the
    // dock island window come from GenieQuery instead of the dock's own layout.
    sealed class DockForm
    {
        public static readonly DockForm Instance = new DockForm();
        IntPtr handle;
        DockForm() { }

        public bool InvokeRequired { get { return false; } }
        public bool IsHandleCreated { get { return true; } }
        public IntPtr Handle
        {
            get
            {
                // rustyfiles' islands are GPUI windows and can be re-made when the dock rebuilds: a cached handle may be dead.
                if (handle != IntPtr.Zero && !Native.IsWindow(handle)) handle = IntPtr.Zero;
                if (handle == IntPtr.Zero) handle = GenieQuery.Dock(IntPtr.Zero);
                return handle;
            }
        }
        public Rectangle Bounds
        {
            get
            {
                IntPtr h = Handle;
                if (h == IntPtr.Zero) return Rectangle.Empty;
                Native.RECT r;
                if (!Native.GetWindowRect(h, out r)) return Rectangle.Empty;
                return Rectangle.FromLTRB(r.Left, r.Top, r.Right, r.Bottom);
            }
        }

        public bool TryIconCenter(IntPtr hwnd, out Point p)
        {
            p = GenieQuery.Anchor(hwnd);
            if (p.IsEmpty) return false;
            IntPtr d = GenieQuery.Dock(hwnd);
            if (d != IntPtr.Zero) handle = d;
            return true;
        }

        public Point ReserveTile(IntPtr hwnd) { return Point.Empty; }
        public void HideTile(IntPtr hwnd) { }
        public void SettleTile(IntPtr hwnd) { }
        public void RebuildSoon() { }

        public IAsyncResult BeginInvoke(Delegate d, params object[] args)
        {
            Done done = new Done();
            try { done.Result = d.DynamicInvoke(args); }
            catch (Exception e) { Program.Log(e); }
            return done;
        }
        public object EndInvoke(IAsyncResult r) { return ((Done)r).Result; }

        sealed class Done : IAsyncResult
        {
            public object Result;
            readonly ManualResetEvent finished = new ManualResetEvent(true);
            public object AsyncState { get { return null; } }
            public WaitHandle AsyncWaitHandle { get { return finished; } }
            public bool CompletedSynchronously { get { return true; } }
            public bool IsCompleted { get { return true; } }
        }
    }

    static class Native
    {
        public const int SW_MINIMIZE = 6;
        public const int SW_SHOWNOACTIVATE = 4;
        public const uint SMTO_ABORTIFHUNG = 2;
        public const uint WM_SYSCOMMAND = 0x0112;
        public const int SC_MINIMIZE = 0xF020;

        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        public static extern uint RegisterWindowMessage(string name);
        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        public static extern IntPtr FindWindow(string cls, string title);
        [DllImport("user32.dll")]
        public static extern bool IsWindow(IntPtr h);
        [DllImport("user32.dll")]
        public static extern IntPtr SendMessageTimeout(IntPtr h, uint msg, IntPtr w, IntPtr l, uint flags, uint timeout, out IntPtr result);
        [DllImport("user32.dll")]
        public static extern bool GetWindowRect(IntPtr h, out RECT r);
        [DllImport("user32.dll")]
        public static extern bool ShowWindowAsync(IntPtr h, int cmd);
        [DllImport("user32.dll")]
        public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
        [DllImport("user32.dll")]
        public static extern void SwitchToThisWindow(IntPtr h, bool altTab);

        [StructLayout(LayoutKind.Sequential)]
        public struct RECT { public int Left, Top, Right, Bottom; }
    }
}
