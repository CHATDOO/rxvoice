param([string]$Id = "", [double]$Level = -1)
# Liste les micros (capture) avec nom + volume ; si -Id et -Level >= 0 : regle CE micro uniquement (id exact).
$src = @'
using System; using System.Runtime.InteropServices;
[StructLayout(LayoutKind.Sequential)] public struct PROPERTYKEY { public Guid fmtid; public int pid; }
[StructLayout(LayoutKind.Explicit)] public struct PROPVARIANT { [FieldOffset(0)] public short vt; [FieldOffset(8)] public IntPtr p; }
[Guid("886d8eeb-8cf2-4446-8d02-cdba1dbdcf99"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IPropertyStore { int GetCount(out uint c); int GetAt(uint i, out PROPERTYKEY k); int GetValue(ref PROPERTYKEY k, out PROPVARIANT v); }
[Guid("5CDF2C82-841E-4546-9722-0CF74078229A"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IAudioEndpointVolume { int f1(); int f2(); int GetChannelCount(out uint c); int SetMasterVolumeLevel(float l, ref Guid g); int SetMasterVolumeLevelScalar(float l, ref Guid g); int GetMasterVolumeLevel(out float l); int GetMasterVolumeLevelScalar(out float l); int a1(); int a2(); int a3(); int a4(); int SetMute(bool m, ref Guid g); int GetMute(out bool m); }
[Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IMMDevice { int Activate(ref Guid iid, int ctx, IntPtr p, [MarshalAs(UnmanagedType.IUnknown)] out object o); int OpenPropertyStore(int a, out IPropertyStore s); int GetId([MarshalAs(UnmanagedType.LPWStr)] out string id); int GetState(out int s); }
[Guid("0BD7A1BE-7A1A-44DB-8397-CC5392387B5E"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IMMDeviceCollection { int GetCount(out uint c); int Item(uint i, out IMMDevice d); }
[Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
public interface IMMDeviceEnumerator { int EnumAudioEndpoints(int flow, int mask, out IMMDeviceCollection c); }
[ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")] public class MMDeviceEnumeratorCo {}
public static class MicVol {
  public static string Run(string target, float level) {
    var en = (IMMDeviceEnumerator)new MMDeviceEnumeratorCo(); IMMDeviceCollection col; en.EnumAudioEndpoints(1, 1, out col);
    uint n; col.GetCount(out n); string res = "";
    for (uint i = 0; i < n; i++) {
      IMMDevice d; col.Item(i, out d); string id; d.GetId(out id);
      string name = "?"; IPropertyStore ps; if (d.OpenPropertyStore(0, out ps) == 0) { var k = new PROPERTYKEY { fmtid = new Guid("a45c254e-df1c-4efd-8020-67d146a850e0"), pid = 14 }; PROPVARIANT v; if (ps.GetValue(ref k, out v) == 0 && v.vt == 31) name = Marshal.PtrToStringUni(v.p); }
      Guid iid = typeof(IAudioEndpointVolume).GUID; object o; d.Activate(ref iid, 23, IntPtr.Zero, out o); var vol = (IAudioEndpointVolume)o;
      Guid ctx = Guid.Empty;
      if (!string.IsNullOrEmpty(target) && level >= 0 && id == target) { vol.SetMasterVolumeLevelScalar(level, ref ctx); vol.SetMute(false, ref ctx); }
      float cur; vol.GetMasterVolumeLevelScalar(out cur); float db; vol.GetMasterVolumeLevel(out db); bool m; vol.GetMute(out m);
      res += string.Format("{0} | {1} | {2}% ({3:0.0} dB) mute={4}\n", id, name, Math.Round(cur * 100), db, m);
    }
    return res;
  }
}
'@
if (-not ("MicVol" -as [type])) { Add-Type -TypeDefinition $src }
[MicVol]::Run($Id, [float]$Level)
