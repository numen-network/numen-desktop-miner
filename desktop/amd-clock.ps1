param([int]$Bus,[int]$Device,[ValidateSet('probe','set','restore')][string]$Action,[int]$MHz=0,[string]$Original='')
$ErrorActionPreference='Stop'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class NumenAdl {
 [UnmanagedFunctionPointer(CallingConvention.Cdecl)] public delegate IntPtr Alloc(int n);
 static Alloc alloc = n => Marshal.AllocHGlobal(n);
 [DllImport("atiadlxx.dll",CallingConvention=CallingConvention.Cdecl)] static extern int ADL_Main_Control_Create(Alloc a,int connected);
 [DllImport("atiadlxx.dll",CallingConvention=CallingConvention.Cdecl)] static extern int ADL_Main_Control_Destroy();
 [DllImport("atiadlxx.dll",CallingConvention=CallingConvention.Cdecl)] static extern int ADL_Adapter_NumberOfAdapters_Get(out int n);
 [DllImport("atiadlxx.dll",CallingConvention=CallingConvention.Cdecl)] static extern int ADL_Adapter_AdapterInfo_Get(IntPtr p,int n);
 [DllImport("atiadlxx.dll",CallingConvention=CallingConvention.Cdecl)] static extern int ADL_Overdrive_Caps(int i,out int supported,out int enabled,out int version);
 [DllImport("atiadlxx.dll",CallingConvention=CallingConvention.Cdecl)] static extern int ADL_Overdrive5_ODParameters_Get(int i,IntPtr p);
 [DllImport("atiadlxx.dll",CallingConvention=CallingConvention.Cdecl)] static extern int ADL_Overdrive5_ODPerformanceLevels_Get(int i,int defaults,IntPtr p);
 [DllImport("atiadlxx.dll",CallingConvention=CallingConvention.Cdecl)] static extern int ADL_Overdrive5_ODPerformanceLevels_Set(int i,IntPtr p);
 static void Check(int r){if(r!=0)throw new Exception("ADL error "+r);}
 static IntPtr Buf(int n){var p=Marshal.AllocHGlobal(n);Marshal.Copy(new byte[n],0,p,n);Marshal.WriteInt32(p,n);return p;}
 public static string Run(int bus,int dev,string action,int mhz,string original){
 Check(ADL_Main_Control_Create(alloc,1));IntPtr a=IntPtr.Zero,p=IntPtr.Zero,l=IntPtr.Zero;
 try{int n;Check(ADL_Adapter_NumberOfAdapters_Get(out n));if(n<1||n>128)throw new Exception("Adapter count");const int size=1572;a=Buf(n*size);for(int j=0;j<n;j++)Marshal.WriteInt32(a,j*size,size);Check(ADL_Adapter_AdapterInfo_Get(a,n*size));int id=-1;
 for(int j=0;j<n;j++){int o=j*size;if(Marshal.ReadInt32(a,o+264)==bus&&Marshal.ReadInt32(a,o+268)==dev&&Marshal.ReadInt32(a,o+272)==0){int v=Marshal.ReadInt32(a,o+4);if(id!=-1&&id!=v)throw new Exception("Ambiguous PCI adapter");id=v;}}
 if(id<0)throw new Exception("PCI adapter unavailable");int supported,enabled,version;Check(ADL_Overdrive_Caps(id,out supported,out enabled,out version));if(supported!=1||enabled!=1||version!=5)throw new Exception("Direct clock control requires enabled Overdrive5; this adapter uses another API");
 p=Buf(56);Check(ADL_Overdrive5_ODParameters_Get(id,p));int count=Marshal.ReadInt32(p,4),min=Marshal.ReadInt32(p,20),max=Marshal.ReadInt32(p,24),step=Marshal.ReadInt32(p,28);if(count<2||count>32||min<=0||max<min||max>400000||step<=0)throw new Exception("Invalid clock capabilities");int len=8+12*count;l=Buf(len);Check(ADL_Overdrive5_ODPerformanceLevels_Get(id,0,l));byte[] bytes=new byte[len];Marshal.Copy(l,bytes,0,len);int top=8+12*(count-1),current=Marshal.ReadInt32(l,top);if(action=="probe")return "{\"min\":"+((min+99)/100)+",\"max\":"+(max/100)+",\"current\":"+(current/100)+",\"original\":\""+Convert.ToBase64String(bytes)+"\"}";
 if(action=="restore"){bytes=Convert.FromBase64String(original);if(bytes.Length!=len||BitConverter.ToInt32(bytes,0)!=len)throw new Exception("Invalid restore data");Marshal.Copy(bytes,0,l,len);}else{int v=checked(mhz*100);if(v<min||v>max)throw new Exception("Clock outside range");v=min+(v-min)/step*step;for(int j=0;j<count-1;j++)if(Marshal.ReadInt32(l,8+j*12)>v)throw new Exception("Clock below lower performance state");Marshal.WriteInt32(l,top,v);}
 int expected=Marshal.ReadInt32(l,top);Check(ADL_Overdrive5_ODPerformanceLevels_Set(id,l));Check(ADL_Overdrive5_ODPerformanceLevels_Get(id,0,l));if(Marshal.ReadInt32(l,top)!=expected)throw new Exception("AMD clock readback mismatch");return "OK";
 }finally{if(a!=IntPtr.Zero)Marshal.FreeHGlobal(a);if(p!=IntPtr.Zero)Marshal.FreeHGlobal(p);if(l!=IntPtr.Zero)Marshal.FreeHGlobal(l);ADL_Main_Control_Destroy();}}
}
'@
[NumenAdl]::Run($Bus,$Device,$Action,$MHz,$Original)
