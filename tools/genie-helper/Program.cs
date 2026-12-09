// The experimental genie helper for rustyfiles' dock.
//
// It is MacDock's Genie.cs (and GenieGpu.cs, VsyncDriver.cs) with MacDock's own dock, settings and windows replaced
// by Stubs.cs. rustyfiles starts it when the dock runs, tells it nothing up front, and answers two questions over a
// window message: where the window's dock icon is, and which island window to slide under. This file only owns the
// hidden window that receives "minimize this window" / "restore this window" from the dock and the parent watch.
using System;
using System.Diagnostics;
using System.IO;
using System.Threading;
using System.Windows.Forms;

namespace MacDock
{
    static class Program
    {
        public static readonly uint WmRequest = Native.RegisterWindowMessage("RustyfilesGenieRequest");
        // Told to the dock once a restored window is up (but still not activated): the dock has the user's click and brings it
        // forward itself, as it does for any other click on an icon.
        public static readonly uint WmRestored = Native.RegisterWindowMessage("RustyfilesGenieRestored");
        const string WindowClass = "RustyfilesGenieHelperWnd";
        // Kept in a static field: a local NativeWindow the JIT stops using is collected, and its finalizer destroys
        // the window (the dock then cannot find the helper any more, about 30 s after the first animation).
        static HelperWindow window;
        static readonly object logGate = new object();

        [STAThread]
        static void Main(string[] args)
        {
            int parent = 0;
            for (int i = 0; i + 1 < args.Length; i++)
                if (args[i] == "--parent") int.TryParse(args[i + 1], out parent);

            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            window = new HelperWindow();
            CreateParams cp = new CreateParams();
            cp.Caption = "rustyfiles genie helper";
            cp.Style = unchecked((int)0x80000000); // WS_POPUP
            cp.ExStyle = 0x00000080; // WS_EX_TOOLWINDOW
            cp.X = -32000; cp.Y = -32000; cp.Width = 0; cp.Height = 0;
            window.CreateHandle(cp);
            Log("helper started, parent " + parent);

            Genie.Install();
            if (parent > 0)
            {
                try
                {
                    Process p = Process.GetProcessById(parent);
                    Thread watch = new Thread(delegate()
                    {
                        try { p.WaitForExit(); } catch { }
                        // Put back what the effect changed (uncalm windows, the session's animation switch), as MacDock does on quit.
                        try { Genie.Uninstall(); } catch { }
                        Environment.Exit(0);
                    });
                    watch.IsBackground = true;
                    watch.Name = "parent";
                    watch.Start();
                }
                catch (Exception e)
                {
                    // The dock is already gone (or the id was wrong): nobody to animate for. Leave the windows and the
                    // session the way a normal stop would.
                    Log(e);
                    try { Genie.Uninstall(); } catch { }
                    Application.Exit();
                    return;
                }
            }
            Application.Run();
        }

        // Minimizes the window the dock asked for. Normally the show-window call is enough. A program running with more rights
        // than ours (Task Manager started as administrator) refuses it (error 5): its own system command still minimizes it.
        internal static void MinimizeWindow(IntPtr hwnd)
        {
            if (Native.ShowWindowAsync(hwnd, Native.SW_MINIMIZE)) return;
            IntPtr result;
            if (Native.SendMessageTimeout(hwnd, Native.WM_SYSCOMMAND, new IntPtr(Native.SC_MINIMIZE), IntPtr.Zero, Native.SMTO_ABORTIFHUNG, 500, out result) == IntPtr.Zero)
                Log("minimize refused for 0x" + hwnd.ToString("X"));
        }

        // Puts the restored window back on screen without activating it. Activating it from this process would be refused (it never
        // received the user's click), and Windows would flash the window's taskbar button instead, which is a notification dot on
        // the app's icon as far as the dock can tell. The dock did receive the click: it activates the window when the picture lands.
        // A window with more rights than ours cannot be shown from here (error 5); SwitchToThisWindow is how Alt+Tab still brings
        // it back (and it activates it, without the refused foreground call that would flash it).
        internal static void RestoreWindow(IntPtr hwnd)
        {
            if (Native.ShowWindowAsync(hwnd, Native.SW_SHOWNOACTIVATE))
            {
                IntPtr q = GenieQuery.QueryHandle();
                if (q != IntPtr.Zero) Native.PostMessage(q, WmRestored, IntPtr.Zero, hwnd);
                return;
            }
            Native.SwitchToThisWindow(hwnd, true);
        }

        public static void Log(string s)
        {
            try
            {
                lock (logGate)
                {
                    File.AppendAllText(Path.Combine(Path.GetTempPath(), "rustyfiles-genie.log"),
                        DateTime.Now.ToString("HH:mm:ss.fff ") + s + Environment.NewLine);
                }
            }
            catch { }
        }

        public static void Log(Exception e) { Log(e.ToString()); }
    }

    sealed class HelperWindow : NativeWindow
    {
        protected override void WndProc(ref Message m)
        {
            if (m.Msg == 0x0002) Program.Log("helper window destroyed"); // WM_DESTROY, for the log
            if (m.Msg == (int)Program.WmRequest)
            {
                IntPtr hwnd = m.LParam;
                int op = m.WParam.ToInt32();
                bool ok = false;
                if (op == 1) ok = Genie.TryMinimize(hwnd, delegate { Program.MinimizeWindow(hwnd); });
                else if (op == 2) ok = Genie.TryRestore(hwnd, delegate { Program.RestoreWindow(hwnd); });
                else if (op == 4) ok = Genie.Toggle(hwnd, delegate { Program.RestoreWindow(hwnd); }); // click while the effect runs
                else if (op == 3)
                {
                    // The dock is stopping: MacDock's Uninstall puts the windows and the session's animation switch back.
                    try { Genie.Uninstall(); } catch (Exception e) { Program.Log(e); }
                    ok = true;
                    Application.ExitThread();
                }
                Program.Log("request op=" + op + " hwnd=" + hwnd.ToString("X") + " -> " + ok);
                m.Result = ok ? new IntPtr(1) : IntPtr.Zero;
                return;
            }
            base.WndProc(ref m);
        }
    }
}
