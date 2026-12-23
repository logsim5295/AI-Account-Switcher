//! 실행 파일에 아이콘과 버전 정보, 매니페스트를 넣는다.

use std::path::PathBuf;

// 이전 버전의 업데이트 기능은 내려받은 파일의 이 이름과 버전을 보고 같은 제품인지 확인한다.
// 이름을 바꾸면 이미 깔린 프로그램이 새 버전을 받아들이지 않는다.
const ORIGINAL_FILENAME: &str = "AIAccountSwitcher.dll";
const PRODUCT: &str = "AIAccountSwitcher";

// 탐색기와 작업 표시줄에 보이는 실행 파일 아이콘
const ICON: &str = "assets/icon-options/ribbon.ico";

// 화면 배율을 모니터마다 따르고, 새 모양의 컨트롤을 쓴다
const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">
  <assemblyIdentity type="win32" name="AIAccountSwitcher" version="1.0.0.0"/>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
                        processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <asmv3:application>
    <asmv3:windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </asmv3:windowsSettings>
  </asmv3:application>
</assembly>
"#;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={ICON}");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    let version = std::env::var("CARGO_PKG_VERSION").expect("cargo 가 버전을 알려 준다");
    let numbers: Vec<u16> = version.split('.').map(|part| part.parse().expect("버전은 숫자 세 자리다")).collect();
    let [major, minor, patch] = numbers[..] else {
        panic!("버전은 숫자 세 자리여야 합니다: {version}");
    };

    let out = PathBuf::from(std::env::var("OUT_DIR").expect("cargo 가 출력 폴더를 알려 준다"));
    std::fs::write(out.join("app.manifest"), MANIFEST).expect("매니페스트를 쓰지 못했습니다");
    // 스크립트 옆에 두어 경로를 따로 적지 않는다
    std::fs::copy(ICON, out.join("app.ico")).expect("아이콘을 복사하지 못했습니다");

    let script = format!(
        r#"#pragma code_page(65001)
1 ICON "app.ico"
1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "000004b0"
    BEGIN
      VALUE "CompanyName", "{PRODUCT}"
      VALUE "FileDescription", "{PRODUCT}"
      VALUE "FileVersion", "{version}.0"
      VALUE "InternalName", "{ORIGINAL_FILENAME}"
      VALUE "OriginalFilename", "{ORIGINAL_FILENAME}"
      VALUE "ProductName", "{PRODUCT}"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0, 1200
  END
END
1 24 "app.manifest"
"#
    );
    let script_path = out.join("app.rc");
    std::fs::write(&script_path, script).expect("리소스 스크립트를 쓰지 못했습니다");

    // 실행 파일에만 넣는다. 테스트 실행 파일에는 넣지 않는다.
    embed_resource::compile_for(&script_path, ["AIAccountSwitcher"], embed_resource::NONE)
        .manifest_required()
        .expect("리소스를 넣지 못했습니다");
}
