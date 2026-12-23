Set fso = CreateObject("Scripting.FileSystemObject")
dir = fso.GetParentFolderName(WScript.ScriptFullName)
cfg = dir & "\config.json"
If Not fso.FileExists(cfg) Then
  fso.CopyFile dir & "\config.example.json", cfg
End If
Set sh = CreateObject("WScript.Shell")
sh.CurrentDirectory = dir
sh.Run """" & dir & "\Tiku-Bridge.exe""", 1, False
