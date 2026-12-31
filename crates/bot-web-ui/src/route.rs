//! Pemilihan tampilan dari path dan hash URL.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Login,
    Dashboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Ringkasan,
    Trade,
    Audit,
    Sistem,
}

impl Page {
    pub const ALL: [Page; 4] = [Page::Ringkasan, Page::Trade, Page::Audit, Page::Sistem];

    pub fn hash(self) -> &'static str {
        match self {
            Page::Ringkasan => "#/",
            Page::Trade => "#/trade",
            Page::Audit => "#/audit",
            Page::Sistem => "#/sistem",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Page::Ringkasan => "Ringkasan",
            Page::Trade => "Trade",
            Page::Audit => "Audit",
            Page::Sistem => "Sistem",
        }
    }
}

pub fn view_for_path(path: &str) -> View {
    if path == "/login" {
        View::Login
    } else {
        View::Dashboard
    }
}

/// Hash tidak dikenal, kosong, atau "#/" jatuh ke Ringkasan.
pub fn page_for_hash(hash: &str) -> Page {
    Page::ALL
        .into_iter()
        .find(|p| p.hash() == hash)
        .unwrap_or(Page::Ringkasan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_selects_view() {
        assert_eq!(view_for_path("/login"), View::Login);
        assert_eq!(view_for_path("/"), View::Dashboard);
        assert_eq!(view_for_path("/login/"), View::Dashboard);
    }

    #[test]
    fn hash_selects_page() {
        assert_eq!(page_for_hash(""), Page::Ringkasan);
        assert_eq!(page_for_hash("#"), Page::Ringkasan);
        assert_eq!(page_for_hash("#/"), Page::Ringkasan);
        assert_eq!(page_for_hash("#/trade"), Page::Trade);
        assert_eq!(page_for_hash("#/audit"), Page::Audit);
        assert_eq!(page_for_hash("#/sistem"), Page::Sistem);
        assert_eq!(page_for_hash("#/nope"), Page::Ringkasan);
    }

    #[test]
    fn every_page_round_trips() {
        for page in Page::ALL {
            assert_eq!(page_for_hash(page.hash()), page);
        }
    }
}
