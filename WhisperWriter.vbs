Set WshShell = CreateObject("WScript.Shell")
WshShell.CurrentDirectory = "C:\WorkArea\AI\whisper-writer"
WshShell.Run "python run.py", 0, False