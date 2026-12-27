// Entomatica's Windows microphone recorder, the counterpart of arecord on Linux (speech.js runs it).
// Records the default input device as 16 kHz mono 16-bit PCM with winmm's waveIn API (part of Windows) and writes it raw to
// stdout in 100 ms chunks until it is killed or stdout closes. Errors go to stderr with exit code 1.
// Built with the .NET Framework compiler that ships with Windows (C# 5) when the sidebar is packaged; see recorder\build.js.
//
// Adapted from Robert's own Entomatical: wrapper/recorder.cs, repository r-spring/entomatical,
// branch development/entomatica, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE
// file. Changed: the name in its messages (Entomatica, not Entomatical) and these comments. It records the same way.
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;

static class Recorder {
  [StructLayout(LayoutKind.Sequential)]
  struct WaveFormat { public ushort Tag, Channels; public uint Rate, BytesPerSecond; public ushort BlockAlign, Bits, Size; }
  [StructLayout(LayoutKind.Sequential)]
  struct WaveHeader { public IntPtr Data; public uint Length, Recorded; public IntPtr User; public uint Flags, Loops; public IntPtr Next, Reserved; }

  [DllImport("winmm.dll")] static extern int waveInOpen(out IntPtr handle, uint device, ref WaveFormat format, IntPtr callback, IntPtr instance, uint flags);
  [DllImport("winmm.dll")] static extern int waveInPrepareHeader(IntPtr handle, IntPtr header, int size);
  [DllImport("winmm.dll")] static extern int waveInUnprepareHeader(IntPtr handle, IntPtr header, int size);
  [DllImport("winmm.dll")] static extern int waveInAddBuffer(IntPtr handle, IntPtr header, int size);
  [DllImport("winmm.dll")] static extern int waveInStart(IntPtr handle);
  [DllImport("winmm.dll")] static extern int waveInReset(IntPtr handle);
  [DllImport("winmm.dll")] static extern int waveInClose(IntPtr handle);

  [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr CreateEvent(IntPtr attrs, bool manualReset, bool initialState, string name);
  [DllImport("kernel32.dll", SetLastError = true)] static extern bool SetEvent(IntPtr handle);
  [DllImport("kernel32.dll", SetLastError = true)] static extern uint WaitForSingleObject(IntPtr handle, uint ms);
  [DllImport("kernel32.dll", SetLastError = true)] static extern bool CloseHandle(IntPtr handle);
  [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr GetStdHandle(int nStdHandle);
  [DllImport("kernel32.dll", SetLastError = true)] static extern uint GetFileType(IntPtr handle);
  [DllImport("kernel32.dll", SetLastError = true)] static extern bool WriteFile(IntPtr handle, byte[] buffer, uint count, out uint written, IntPtr overlapped);

  const uint WAVE_MAPPER = 0xFFFFFFFF; // the default recording device
  const uint CALLBACK_EVENT = 0x00050000;
  const uint WHDR_DONE = 1;
  const uint WAIT_OBJECT_0 = 0, WAIT_TIMEOUT = 0x00000102;
  const uint WAIT_MS = 500;
  const int STALL_MS = 5000;
  const int STD_INPUT_HANDLE = -10;
  const int STD_OUTPUT_HANDLE = -11;
  const uint FILE_TYPE_PIPE = 0x0003;
  const int ERROR_BROKEN_PIPE = 109, ERROR_NO_DATA = 232;
  const int CHUNK = 3200, BUFFERS = 8; // 100 ms each at 16 kHz mono 16-bit

  static readonly byte[] Empty = new byte[0];
  static int stopRequested = 0;

  static bool StdoutClosed(IntPtr handle) {
    if (handle == IntPtr.Zero || handle == new IntPtr(-1)) return false;
    uint written;
    if (WriteFile(handle, Empty, 0, out written, IntPtr.Zero)) return false;
    int err = Marshal.GetLastWin32Error();
    return err == ERROR_BROKEN_PIPE || err == ERROR_NO_DATA;
  }

  static int Fail(string what, int code) { Console.Error.WriteLine("Entomatica recorder: " + what + " failed (MMRESULT " + code + "). Is a microphone connected and allowed in Settings > Privacy > Microphone?"); return 1; }

  static int Main() {
    var fmt = new WaveFormat { Tag = 1, Channels = 1, Rate = 16000, BytesPerSecond = 32000, BlockAlign = 2, Bits = 16, Size = 0 };
    IntPtr evt = CreateEvent(IntPtr.Zero, false, false, null);
    if (evt == IntPtr.Zero) return Fail("CreateEvent", Marshal.GetLastWin32Error());
    IntPtr wave = IntPtr.Zero;
    bool resetDone = false;
    int size = Marshal.SizeOf(typeof(WaveHeader));
    var headers = new IntPtr[BUFFERS];
    var dataPtrs = new IntPtr[BUFFERS];
    var prepared = new bool[BUFFERS];
    Stream output = null;
    Console.CancelKeyPress += delegate(object sender, ConsoleCancelEventArgs e) {
      e.Cancel = true;
      Interlocked.Exchange(ref stopRequested, 1);
      SetEvent(evt);
    };
    IntPtr stdinHandle = GetStdHandle(STD_INPUT_HANDLE);
    if (stdinHandle != IntPtr.Zero && stdinHandle != new IntPtr(-1) && GetFileType(stdinHandle) == FILE_TYPE_PIPE) {
      var stdinWatcher = new Thread(delegate() {
        try {
          using (Stream input = Console.OpenStandardInput()) {
            var buf = new byte[64];
            while (input.Read(buf, 0, buf.Length) > 0) { }
          }
        } catch { }
        Interlocked.Exchange(ref stopRequested, 1);
        SetEvent(evt);
      });
      stdinWatcher.IsBackground = true;
      stdinWatcher.Start();
    }
    try {
      int r = waveInOpen(out wave, WAVE_MAPPER, ref fmt, evt, IntPtr.Zero, CALLBACK_EVENT);
      if (r != 0) return Fail("waveInOpen", r);
      for (int i = 0; i < BUFFERS; i++) { // header and data in unmanaged memory: the driver writes into them
        headers[i] = Marshal.AllocHGlobal(size);
        dataPtrs[i] = Marshal.AllocHGlobal(CHUNK);
        Marshal.StructureToPtr(new WaveHeader { Data = dataPtrs[i], Length = CHUNK }, headers[i], false);
        if ((r = waveInPrepareHeader(wave, headers[i], size)) != 0) return Fail("waveInPrepareHeader", r);
        prepared[i] = true;
        if ((r = waveInAddBuffer(wave, headers[i], size)) != 0) return Fail("waveInAddBuffer", r);
      }
      if ((r = waveInStart(wave)) != 0) return Fail("waveInStart", r);
      output = Console.OpenStandardOutput();
      IntPtr stdoutHandle = GetStdHandle(STD_OUTPUT_HANDLE);
      var chunk = new byte[CHUNK];
      try {
        int flagsOffset = Marshal.OffsetOf(typeof(WaveHeader), "Flags").ToInt32();
        for (int i = 0; ; i = (i + 1) % BUFFERS) { // buffers come back in the order they were added
          int waited = 0;
          bool stopping = false;
          while ((Marshal.ReadInt32(headers[i], flagsOffset) & (int)WHDR_DONE) == 0) {
            if (Interlocked.CompareExchange(ref stopRequested, 0, 0) != 0) { stopping = true; break; }
            uint w = WaitForSingleObject(evt, WAIT_MS);
            if ((Marshal.ReadInt32(headers[i], flagsOffset) & (int)WHDR_DONE) != 0) break;
            if (Interlocked.CompareExchange(ref stopRequested, 0, 0) != 0) { stopping = true; break; }
            if (w == WAIT_TIMEOUT) {
              if (StdoutClosed(stdoutHandle)) return 0;
              waited += (int)WAIT_MS;
              if (waited >= STALL_MS) {
                Console.Error.WriteLine("Entomatica recorder: microphone stopped delivering audio (device disconnected or stalled).");
                return 1;
              }
            } else if (w != WAIT_OBJECT_0) {
              return Fail("WaitForSingleObject", Marshal.GetLastWin32Error());
            }
          }
          if (stopping || Interlocked.CompareExchange(ref stopRequested, 0, 0) != 0) {
            waveInReset(wave);
            resetDone = true;
            Thread.MemoryBarrier();
            for (int k = 0; k < BUFFERS; k++) {
              int idx = (i + k) % BUFFERS;
              if ((Marshal.ReadInt32(headers[idx], flagsOffset) & (int)WHDR_DONE) == 0) continue;
              var doneHdr = (WaveHeader)Marshal.PtrToStructure(headers[idx], typeof(WaveHeader));
              int recBytes = (int)Math.Min(doneHdr.Recorded, (uint)CHUNK);
              if (recBytes > 0) {
                Marshal.Copy(doneHdr.Data, chunk, 0, recBytes);
                output.Write(chunk, 0, recBytes);
              }
            }
            output.Flush();
            return 0;
          }
          Thread.MemoryBarrier();
          var h = (WaveHeader)Marshal.PtrToStructure(headers[i], typeof(WaveHeader));
          int n = (int)Math.Min(h.Recorded, (uint)CHUNK);
          if (n > 0) {
            Marshal.Copy(h.Data, chunk, 0, n);
            output.Write(chunk, 0, n);
            output.Flush();
          }
          h.Flags &= ~WHDR_DONE; h.Recorded = 0;
          Marshal.StructureToPtr(h, headers[i], false);
          if ((r = waveInAddBuffer(wave, headers[i], size)) != 0) return Fail("waveInAddBuffer", r);
        }
      } catch (IOException) { return 0; } // Entomatica closed the pipe: done
    } finally {
      if (wave != IntPtr.Zero) {
        if (!resetDone) waveInReset(wave);
        for (int i = 0; i < BUFFERS; i++) {
          if (prepared[i] && headers[i] != IntPtr.Zero) waveInUnprepareHeader(wave, headers[i], size);
        }
        waveInClose(wave);
      }
      for (int i = 0; i < BUFFERS; i++) {
        if (dataPtrs[i] != IntPtr.Zero) Marshal.FreeHGlobal(dataPtrs[i]);
        if (headers[i] != IntPtr.Zero) Marshal.FreeHGlobal(headers[i]);
      }
      if (output != null) { try { output.Dispose(); } catch (IOException) { } }
      CloseHandle(evt);
    }
  }
}
