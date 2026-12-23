//! 새 버전 확인과 설치. 사용자가 동의했을 때만 내려받는다.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::panel::{glyph, Cmd, PanelRow};
use crate::tray_app::{App, PRODUCT_NAME, TITLE};
use crate::update_client::{AppUpdate, UpdateClient, Version};
use crate::{dialogs, log, update_installer, Error, Result, APP_VERSION};

// Windows 로그인 직후 네트워크 연결이 늦을 수 있어, 닿지 못하면 이만큼 기다렸다가 한 번 더 묻는다
const RETRY_DELAY: Duration = Duration::from_secs(30);
const RELEASE_BALLOON_MS: u32 = 10_000;
const BYTES_PER_MB: f64 = 1_048_576.0;

pub(crate) struct Updates {
    client: Arc<UpdateClient>,

    // 프로그램을 끝낼 때 켠다. 진행 중이던 확인과 내려받기를 그만두게 한다.
    cancelled: Arc<AtomicBool>,
    pub available: Option<AppUpdate>,
    checking: bool,

    // 지금 떠 있는 풍선 알림이 새 버전 알림인지. 누르면 업데이트할지 묻는다.
    pub balloon: bool,
    pub installing: bool,
}

impl Updates {
    pub fn new() -> Self {
        Self {
            client: Arc::new(UpdateClient::github()),
            cancelled: Arc::new(AtomicBool::new(false)),
            available: None,
            checking: false,
            balloon: false,
            installing: false,
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

impl App {
    pub fn start_update_check(&mut self) {
        self.check_updates(false);
    }

    pub(crate) fn update_row(&self) -> PanelRow {
        if self.updates.installing {
            PanelRow::new(glyph::DOWNLOAD, "업데이트 설치 중...")
        } else if self.updates.checking {
            PanelRow::new(glyph::REFRESH, "업데이트 확인 중...")
        } else if let Some(update) = &self.updates.available {
            PanelRow::new(glyph::DOWNLOAD, "지금 업데이트")
                .value(format!("v{}", update.version))
                .click(self.act(Cmd::OfferUpdate))
        } else {
            PanelRow::new(glyph::REFRESH, "업데이트 확인").click(self.act(Cmd::CheckUpdate))
        }
    }

    pub(crate) fn check_updates(&mut self, manual: bool) {
        if self.updates.checking || self.updates.installing {
            return;
        }

        self.updates.checking = true;
        let client = self.updates.client.clone();
        let cancelled = self.updates.cancelled.clone();
        self.spawn(
            move || {
                let current = Version::current();
                let result = client.check(current);
                if manual || cancelled.load(Ordering::Relaxed) || !matches!(result, Err(Error::Io(_))) {
                    return result;
                }
                std::thread::sleep(RETRY_DELAY);
                client.check(current)
            },
            move |app, result| app.update_checked(manual, result),
        );
    }

    fn update_checked(&mut self, manual: bool, result: Result<Option<AppUpdate>>) {
        self.updates.checking = false;
        if self.updates.is_cancelled() {
            return;
        }

        match result {
            Ok(available) => {
                self.updates.available = available;
                match (&self.updates.available, manual) {
                    (Some(update), false) => {
                        let title = format!("{PRODUCT_NAME} v{} 출시", update.version);
                        self.updates.balloon = true;
                        self.balloon(&title, "알림을 클릭하면 업데이트 여부를 선택할 수 있습니다.", RELEASE_BALLOON_MS);
                    }
                    (None, true) => dialogs::info(TITLE, &format!("최신 버전(v{APP_VERSION})을 사용하고 있습니다.")),
                    _ => {}
                }
                self.reload_panel();
                if manual && self.updates.available.is_some() {
                    self.offer_update();
                }
            }
            Err(error) => {
                log!("[업데이트] 확인 실패 {error}");
                if manual {
                    dialogs::error(
                        TITLE,
                        "업데이트를 확인할 수 없습니다. 잠시 후 다시 시도하거나 설정에서 릴리스 노트를 열어 주세요.",
                    );
                }
                self.reload_panel();
            }
        }
    }

    pub(crate) fn offer_update(&mut self) {
        let Some(update) = self.updates.available.clone() else {
            return;
        };
        if self.busy || self.updates.is_cancelled() {
            return;
        }

        self.updates.balloon = false;
        let question = format!(
            "v{APP_VERSION}에서 v{}으로 업데이트할까요?\n\n\
             GitHub에서 {:.1} MB를 내려받아 검증한 뒤 이 프로그램만 다시 시작합니다.\n\
             나중에 설정에서도 업데이트할 수 있습니다.",
            update.version,
            update.size as f64 / BYTES_PER_MB
        );
        if !dialogs::confirm_default_no(&format!("{PRODUCT_NAME} 업데이트"), &question) {
            return;
        }

        self.busy = true;
        self.updates.installing = true;
        self.reload_panel();
        self.notify(&format!("v{}을 내려받고 있습니다. 설치 후 자동으로 다시 시작합니다.", update.version));

        let client = self.updates.client.clone();
        let cancelled = self.updates.cancelled.clone();
        let version = update.version;
        self.spawn(
            move || update_installer::install(&client, &update, &cancelled),
            move |app, result| app.update_installed(version, result),
        );
    }

    fn update_installed(&mut self, version: Version, result: Result<()>) {
        if let Err(error) = result {
            self.busy = false;
            self.updates.installing = false;
            self.updates.available = None;
            if !self.updates.is_cancelled() {
                log!("[업데이트] 설치 실패 {error}");
                self.reload_panel();
                dialogs::error(
                    TITLE,
                    &format!("업데이트하지 못했습니다. 설정에서 다시 확인하거나 직접 다운로드해 주세요.\n\n{error}"),
                );
            }
            return;
        }

        log!("[업데이트] v{version} 설치를 위해 종료");
        self.exit();
    }
}
