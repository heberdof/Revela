//! The camera's lens correction on a real file. Needs a RAW; the path comes from the
//! environment, so the test is ignored until asked for:
//! `REVELA_TEST_RAW=<file> cargo test -p revela-abrir -- --ignored --nocapture`

#[test]
#[ignore = "needs a RAW file named by REVELA_TEST_RAW"]
fn a_raw_with_a_calibration_comes_out_corrected_and_one_without_is_left_alone() {
    let Some(path) = std::env::var_os("REVELA_TEST_RAW") else {
        return eprintln!("REVELA_TEST_RAW is not set");
    };
    let path = std::path::Path::new(&path);
    let plain = revela_abrir::open(path).expect("opens");
    assert_eq!(plain.lens_corrected, None, "nothing is corrected unless asked");
    let asked = revela_abrir::open_with(path, true).expect("opens with the correction");
    eprintln!(
        "calibration: {}; corrected (distortion, fringes, vignetting): {:?}",
        asked.lens_calibration, asked.lens_corrected
    );
    eprintln!(
        "size {}x{} -> {}x{}",
        plain.width, plain.height, asked.width, asked.height
    );
    if asked.lens_calibration {
        assert!(
            asked.lens_corrected.is_some_and(|c| c.iter().any(|&d| d)),
            "the file has a calibration and nothing was corrected"
        );
    } else {
        assert_eq!((plain.width, plain.height), (asked.width, asked.height));
        assert!(
            plain.rgb == asked.rgb,
            "without a calibration the photo is the same"
        );
    }
}
