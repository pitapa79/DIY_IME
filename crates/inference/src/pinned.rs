//! 固定した llama.cpp 公式ビルド（CPU版）の版と、各DLLのSHA-256。
//!
//! 取得元：`https://github.com/ggml-org/llama.cpp/releases/download/b13024/llama-b13024-bin-win-cpu-x64.zip`
//! （zip の SHA-256 は [`ZIP_SHA256`]）。`scripts/fetch-llama-cpp.ps1` が取得・照合・展開する。
//! 版を上げるときは、この表・API互換（`llama.rs` の構造体の配置）・計測を同じPRで更新する。

pub const RELEASE: &str = "b13024";
pub const ZIP_NAME: &str = "llama-b13024-bin-win-cpu-x64.zip";
pub const ZIP_SHA256: &str = "d081e58e8c7428774e6bb512cc0c68f35bb274c145e49186369edb1ddba7364a";

/// 推論Workerが読み込んでよいDLLの一覧。実行フォルダーにこれ以外のDLLがあれば拒否する。
pub const DLLS: &[(&str, &str)] = &[
    (
        "llama.dll",
        "573583a4efdd7c247123536a96f481e6652786243662066a912c6e5344b4b26c",
    ),
    (
        "ggml.dll",
        "20b543b58832e8060d8d3d074e8395fc73c8bdb95bd31303eff4ae2d49659fa9",
    ),
    (
        "ggml-base.dll",
        "39b8e5940bc4e14bef3c72fbef7e0bd798e37c32ff8a83851775d1449e729552",
    ),
    (
        "libomp.dll",
        "1e4222f195d84e7355109d778e751dfe3c085e42c947f7fe3d7853181329dd40",
    ),
    (
        "ggml-cpu-alderlake.dll",
        "d6c88b1914f9bf25a80c88842deb31be5a079c32ad73b41578c6f277473c616b",
    ),
    (
        "ggml-cpu-cannonlake.dll",
        "ad77e2575f33e87052d68a7f149e52581c98c610bfcff7b3a888c1cedbf21829",
    ),
    (
        "ggml-cpu-cascadelake.dll",
        "fb4274aed4071fc1c7ab78c6fdcff8b54dd74f1847c5fa6684e900d51ee5880f",
    ),
    (
        "ggml-cpu-cooperlake.dll",
        "5c968dc7226239fd9772d10cd932f02599660729a3f605a543210b76da11cd3a",
    ),
    (
        "ggml-cpu-haswell.dll",
        "4b31fa35680371cc91f7f772cac5d156ff5f9b04d55e733bc2e88dda48f55512",
    ),
    (
        "ggml-cpu-icelake.dll",
        "c955b0b0e4a56de5187c329cd1bd5a17b9a522bebd13c886512bb648aa7ea4c4",
    ),
    (
        "ggml-cpu-ivybridge.dll",
        "ec137ef6a29bcbd0bccf1d5dcd39823bb2537ff25b670d677331c8f190a4a4c9",
    ),
    (
        "ggml-cpu-piledriver.dll",
        "13853aa7091293f91eaa67a47ea4271392d26b7291cffd2c51eed59beee5e63b",
    ),
    (
        "ggml-cpu-sandybridge.dll",
        "82acd858f697d7b7aedbfbbf1e74023d8a45d0e6a5c645ffd2bd177e67515849",
    ),
    (
        "ggml-cpu-sapphirerapids.dll",
        "a62f1110d17e7ffa7f6f31d6acb03b0ddb44f17cb46d1d646851462dfed443f2",
    ),
    (
        "ggml-cpu-skylakex.dll",
        "9c5a640afd1d88cc3d2fb36910f55824195bdb1d2164a0e5cd975892aa3c0c85",
    ),
    (
        "ggml-cpu-sse42.dll",
        "7fbaa5d71f9dd5132c3ed33edeb7364de26f2c7fa856f52aae5bf8214b417923",
    ),
    (
        "ggml-cpu-x64.dll",
        "635c9fc9769c873e183b7fa2662d1dd2a4ccc8210281e3b77f07dc9cd1a38727",
    ),
    (
        "ggml-cpu-zen4.dll",
        "b99931437efd190aca8e89191218ed2d5c96241a6641dacfc241aa56df12c169",
    ),
];

pub fn expected_sha256(name: &str) -> Option<&'static str> {
    DLLS.iter()
        .find(|(file, _)| file.eq_ignore_ascii_case(name))
        .map(|(_, hash)| *hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_table_is_unique_lowercase_hex() {
        let mut names: Vec<_> = DLLS
            .iter()
            .map(|(name, _)| name.to_ascii_lowercase())
            .collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), DLLS.len());
        for (_, hash) in DLLS.iter().chain([&("zip", ZIP_SHA256)]) {
            assert_eq!(hash.len(), 64);
            assert!(
                hash.bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            );
        }
        assert!(expected_sha256("LLAMA.DLL").is_some());
        assert!(expected_sha256("ggml-vulkan.dll").is_none());
    }
}
