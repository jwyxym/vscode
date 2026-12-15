; Tauri includes this file before defining MAINBINARYNAME. Expand it only inside hooks.
!include LogicLib.nsh
!define T2CODE_KEY "Software\cn.jwyxym.vscode\ShellIntegration"
!define T2CODE_VERB "Tauri2VSCode.Open"

!macro T2CODE_NotifyPath
	System::Call 'user32::SendMessageTimeoutW(p 0xffff, i 0x001a, p 0, w "Environment", i 2, i 3000, *p .r9)'
!macroend

; Read the raw (unexpanded) user PATH, preserving its registry type. If the value
; exceeds NSIS's string buffer, leave it alone instead of silently truncating it.
!macro T2CODE_ReadPath bail
	StrCpy $0 ""
	StrCpy $1 0
	StrCpy $2 0
	System::Call 'advapi32::RegGetValueW(p 0x80000001, w "Environment", w "Path", i 0x10000006, *i .r1, p 0, *i .r2) i .r3'
	${If} $3 = 2
		StrCpy $1 2
	${Else}
		IntOp $4 ${NSIS_MAX_STRLEN} * 2
		${If} $3 != 0
		${OrIf} $2 > $4
			Goto ${bail}
		${EndIf}
		ClearErrors
		ReadRegStr $0 HKCU "Environment" "Path"
		IfErrors ${bail}
	${EndIf}
!macroend

!macro T2CODE_WritePath bail
	ClearErrors
	${If} $1 = 1
		WriteRegStr HKCU "Environment" "Path" "$0"
	${Else}
		WriteRegExpandStr HKCU "Environment" "Path" "$0"
	${EndIf}
	IfErrors ${bail}
	!insertmacro T2CODE_NotifyPath
!macroend

; Use the OS search path, not a command shell or text assembled from user input.
!macro T2CODE_Probe file
	System::Call 'kernel32::SearchPathW(p 0, w "${file}", p 0, i ${NSIS_MAX_STRLEN}, w .r4, p 0) i .r3'
	${If} $3 != 0
		Goto t2code_existing
	${EndIf}
!macroend

!macro T2CODE_Register key argument
	WriteRegStr HKCU "Software\Classes\${key}\shell\${T2CODE_VERB}" "" "Open with Tauri2 VS Code"
	WriteRegStr HKCU "Software\Classes\${key}\shell\${T2CODE_VERB}" "Icon" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\",0'
	WriteRegStr HKCU "Software\Classes\${key}\shell\${T2CODE_VERB}\command" "" '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" -- $\"${argument}$\"'
!macroend

!macro T2CODE_Unregister key argument
	ReadRegStr $0 HKCU "Software\Classes\${key}\shell\${T2CODE_VERB}\command" ""
	${If} $0 == '$\"$INSTDIR\${MAINBINARYNAME}.exe$\" -- $\"${argument}$\"'
		DeleteRegKey HKCU "Software\Classes\${key}\shell\${T2CODE_VERB}"
	${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
	System::Store "S"
	${If} ${Silent}
	${OrIf} $PassiveMode = 1
	${OrIf} $UpdateMode = 1
		Goto t2code_end
	${EndIf}
	ReadRegStr $5 HKCU "${T2CODE_KEY}" "Bin"
	StrCmp $5 "$INSTDIR\bin" t2code_menu
	IfFileExists "$INSTDIR\bin\code.cmd" 0 t2code_menu
	; The installer can have $INSTDIR as its working directory. Do not mistake
	; the freshly installed code.exe there for the user's existing PATH command.
	SetOutPath "$SYSDIR"
	!insertmacro T2CODE_Probe "code.com"
	!insertmacro T2CODE_Probe "code.exe"
	!insertmacro T2CODE_Probe "code.bat"
	!insertmacro T2CODE_Probe "code.cmd"
	!insertmacro T2CODE_Probe "code.ps1"
	!insertmacro T2CODE_ReadPath t2code_unsafe
	StrLen $3 $0
	StrLen $4 "$INSTDIR\bin"
	IntOp $3 $3 + $4
	IntOp $3 $3 + 2
	IntCmp $3 ${NSIS_MAX_STRLEN} t2code_unsafe 0 t2code_unsafe
	; An embedded semicolon would create extra PATH entries.
	StrCpy $5 "$INSTDIR\bin"
	StrCpy $6 0
	t2code_check:
		StrCpy $4 $5 1 $6
		StrCmp $4 ";" t2code_unsafe
		StrCmp $4 "" t2code_offer
		IntOp $6 $6 + 1
		Goto t2code_check
	t2code_offer:
		MessageBox MB_YESNO|MB_ICONQUESTION "Add code to the PATH for this user?" /SD IDNO IDNO t2code_menu
		${If} $0 == ""
			StrCpy $0 "$5"
		${Else}
			StrCpy $0 "$0;$5"
		${EndIf}
		!insertmacro T2CODE_WritePath t2code_unsafe
		WriteRegStr HKCU "${T2CODE_KEY}" "Bin" "$5"
		Goto t2code_menu
	t2code_existing:
		DetailPrint "Existing code command found; PATH unchanged."
		Goto t2code_menu
	t2code_unsafe:
		DetailPrint "Cannot safely update PATH; left unchanged."
	t2code_menu:
		SetOutPath "$INSTDIR"
		MessageBox MB_YESNO|MB_ICONQUESTION "Add Open with Tauri2 VS Code to Explorer for files, folders and folder backgrounds?" /SD IDNO IDNO t2code_end
		!insertmacro T2CODE_Register "Directory" "%1"
		!insertmacro T2CODE_Register "Directory\Background" "%V"
		!insertmacro T2CODE_Register "*" "%1"
		System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
	t2code_end:
	System::Store "L"
	ClearErrors
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
	System::Store "S"
	${If} $UpdateMode = 1
		Goto t2code_unend
	${EndIf}
	!insertmacro T2CODE_Unregister "Directory" "%1"
	!insertmacro T2CODE_Unregister "Directory\Background" "%V"
	!insertmacro T2CODE_Unregister "*" "%1"
	System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
	ReadRegStr $5 HKCU "${T2CODE_KEY}" "Bin"
	StrCmp $5 "$INSTDIR\bin" 0 t2code_unend
	!insertmacro T2CODE_ReadPath t2code_unend
	; Remove only one exact entry recorded by this installation, scanning from
	; the right because our installer appends rather than taking precedence.
	StrLen $6 $0
	StrCpy $7 $6
	t2code_back:
		IntOp $6 $6 - 1
		IntCmp $6 -1 t2code_segment t2code_unforget 0
		StrCpy $4 $0 1 $6
		StrCmp $4 ";" 0 t2code_back
	t2code_segment:
		IntOp $3 $6 + 1
		IntOp $4 $7 - $3
		StrCpy $8 $0 $4 $3
		StrCmp $8 $5 t2code_remove
		StrCpy $7 $6
		Goto t2code_back
	t2code_remove:
		${If} $6 < 0
			IntOp $7 $7 + 1
			StrCpy $0 $0 "" $7
		${Else}
			StrCpy $8 $0 $6
			StrCpy $4 $0 "" $7
			StrCpy $0 "$8$4"
		${EndIf}
		!insertmacro T2CODE_WritePath t2code_unend
	t2code_unforget:
		DeleteRegValue HKCU "${T2CODE_KEY}" "Bin"
		DeleteRegKey /ifempty HKCU "${T2CODE_KEY}"
	t2code_unend:
	System::Store "L"
	ClearErrors
!macroend
