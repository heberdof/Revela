use super::*;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const W: usize = 600;
const H: usize = 400;

pub(crate) type Ask = Box<dyn Fn(&[u8], usize, usize) -> Result<Plane, Error>>;

/// Remembers the largest piece of memory a thread asked for at once.
struct Watched;

thread_local! {
    static LARGEST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// SAFETY: every call goes to the system's allocator as it came.
unsafe impl std::alloc::GlobalAlloc for Watched {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        let _ = LARGEST.try_with(|l| l.set(l.get().max(layout.size())));
        unsafe { std::alloc::System.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(at, layout) }
    }
}

#[global_allocator]
static WATCHED: Watched = Watched;

/// What `work` gives, and the largest piece of memory it asked for at once on this thread.
pub(crate) fn largest_asked_for<T>(work: impl FnOnce() -> T) -> (T, usize) {
    LARGEST.set(0);
    (work(), LARGEST.get())
}

/// A network, and what it is to find in [`scene`].
pub(crate) struct Net {
    folder: &'static str,
    files: &'static [&'static str],
    /// The largest file that is read.
    most: u64,
    load: fn(&Path) -> Result<Ask, Error>,
    side: usize,
    /// Parts of the scene (left, top, right, bottom, from 0 to 1) that are wholly in the mask and wholly out of it.
    inside: [f32; 4],
    outside: [f32; 4],
}

pub(crate) const NETS: [Net; 3] = [
    Net {
        folder: "sky",
        files: &["sky.param", "sky.bin"],
        most: FILE_MOST,
        load: |folder| Sky::load(folder).map(|n| Box::new(move |p: &[u8], w, h| n.mask(p, w, h)) as Ask),
        side: 384,
        inside: [0.5, 0.05, 1.0, 0.45],
        outside: [0.0, 0.7, 1.0, 0.95],
    },
    Net {
        folder: "person",
        files: &["person.onnx"],
        most: FILE_MOST,
        load: |folder| Person::load(folder).map(|n| Box::new(move |p: &[u8], w, h| n.mask(p, w, h)) as Ask),
        side: 512,
        inside: [0.2, 0.35, 0.3, 0.95],
        outside: [0.5, 0.0, 1.0, 1.0],
    },
    Net {
        folder: "subject",
        files: &["subject.bin"],
        most: subject::FILE_SIZE,
        load: |folder| subject_of(folder, 512),
        side: 512,
        // the person is what the scene is of
        inside: [0.2, 0.35, 0.3, 0.95],
        outside: [0.5, 0.0, 1.0, 1.0],
    },
];

/// Held by whoever has a Subject network on the card: it takes far more of it than the others.
fn one_subject() -> std::sync::MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The Subject network for pictures of `side`, whatever the card says it has free.
fn subject_of(folder: &Path, side: usize) -> Result<Ask, Error> {
    Subject::load_at(folder, |_| Ok(side), Default::default())
        .map(|n| Box::new(move |p: &[u8], w, h| n.mask(p, w, h)) as Ask)
}

pub(crate) fn files(net: &Net) -> PathBuf {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../data/masks")).join(net.folder)
}

/// Without the file of the Subject network the test fails: it is too large for the source tree, and
/// data/masks/subject/LICENSE says how it is made. False, and says so, where the environment says it is left out on
/// purpose.
fn has_files(net: &Net) -> bool {
    let there = net.folder != "subject" || files(net).join(net.files[0]).exists();
    if !there {
        let missing = format!("{} is not in {}", net.files[0], files(net).display());
        assert!(
            std::env::var_os("REVELA_TESTS_WITHOUT_SUBJECT").is_some(),
            "{missing}: the LICENSE there says how it is made"
        );
        skipped(missing);
    }
    there
}

/// Runs the ignored test `name` in a process of its own: what it does to the card, or measures there, is not for the
/// tests beside it.
fn alone(name: &str) {
    if on_card(&NETS[0]).is_none() {
        return;
    }
    revela_render::test_end::alone(&format!("tests::{name}"));
}

#[test]
fn a_card_lost_is_let_go_and_the_next_try_works() {
    alone("lost");
}

#[test]
#[ignore = "run by a_card_lost_is_let_go_and_the_next_try_works"]
fn lost() {
    let Some(ask) = on_card(&NETS[0]) else { return };
    let first = ask(&scene(true), W, H).unwrap();
    // what a driver does when it has no more memory, or starts over
    GPU.lock().unwrap().as_ref().unwrap().1.device.destroy();
    assert!(
        matches!(ask(&scene(true), W, H), Err(Error::Gpu(_))),
        "the card is gone"
    );
    drop(ask);
    for net in &NETS[..2] {
        let again = on_card(net).unwrap()(&scene(true), W, H).unwrap();
        assert!(net.folder != "sky" || again == first);
    }
}

#[test]
fn a_test_program_that_used_the_card_ends_before_the_driver_is_taken_down() {
    alone("ends");
}

#[test]
#[ignore = "run by a_test_program_that_used_the_card_ends_before_the_driver_is_taken_down"]
fn ends() {
    // `alone` has seen that there is a card
    revela_render::test_end::abort_if_the_driver_is_taken_down();
    // and this connection waits for the renderer's own to be made or closed; it takes far less than this
    let one = revela_render::alone();
    let made = std::thread::spawn(|| gpu().map(drop));
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(!made.is_finished());
    drop(one);
    made.join().unwrap().unwrap();
}

#[test]
fn the_card_has_its_memory_back_after_a_mask() {
    if has_files(&NETS[2]) {
        alone("given_back");
    }
}

#[test]
#[ignore = "run by the_card_has_its_memory_back_after_a_mask"]
fn given_back() {
    // the first mask leaves what the driver keeps for as long as the program runs
    let Some(ask) = on_card(&NETS[0]) else { return };
    ask(&scene(true), W, H).unwrap();
    drop(ask);
    let holds =
        || memory::told(&GPU.lock().unwrap().as_ref().unwrap().1.adapter).map(|(_, holds)| holds >> 20);
    let Some(before) = holds() else {
        return skipped("this driver does not tell the memory");
    };
    let ask = on_card(&NETS[2]).unwrap();
    ask(&scene(true), W, H).unwrap();
    let with = holds().unwrap();
    drop(ask);
    let after = holds().unwrap();
    println!("{before} MiB held before, {with} with the network there, {after} after");
    // its numbers alone are 85 MiB; the driver keeps some for its own (our own design: half of that)
    assert!(
        with >= before + 80 && after <= before + 40,
        "{before} MiB held before, {with} with the network there, {after} after"
    );
}

#[test]
fn the_card_has_its_memory_back_after_a_mask_given_up() {
    if has_files(&NETS[2]) {
        alone("given_back_when_given_up");
    }
}

#[test]
fn the_card_has_its_memory_back_after_a_loading_given_up() {
    if has_files(&NETS[2]) {
        alone("given_back_when_half_loaded");
    }
}

#[test]
#[ignore = "run by the_card_has_its_memory_back_after_a_loading_given_up"]
fn given_back_when_half_loaded() {
    let Some(ask) = on_card(&NETS[0]) else { return };
    ask(&scene(true), W, H).unwrap();
    drop(ask);
    let holds =
        || memory::told(&GPU.lock().unwrap().as_ref().unwrap().1.adapter).map(|(_, holds)| holds >> 20);
    let Some(before) = holds() else {
        return skipped("this driver does not tell the memory");
    };
    // given up once the card has most of its tables; one that loads sooner than that is seen is loaded again
    let unwanted = Arc::new(AtomicBool::new(false));
    let with = std::cell::Cell::new(0);
    let given_up = (0..5).any(|_| {
        unwanted.store(false, Ordering::Relaxed);
        let ended = AtomicBool::new(false);
        std::thread::scope(|s| {
            let seen = s.spawn(|| {
                let start = std::time::Instant::now();
                // the end is not told by a loading that panics
                while !ended.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(60) {
                    let now = holds().unwrap();
                    // of the 85 it takes: the rest is the time to be given up in
                    if now >= before + 60 {
                        unwanted.store(true, Ordering::Relaxed);
                        return now;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                0
            });
            let went = Subject::load_at(&files(&NETS[2]), |_| Ok(512), unwanted.clone());
            ended.store(true, Ordering::Relaxed);
            with.set(seen.join().unwrap());
            went.is_err()
        })
    });
    assert!(given_up, "it always ended before it was given up");
    let (with, after) = (with.get(), holds().unwrap());
    println!("{before} MiB held before, {with} with the network there, {after} after");
    assert!(
        with >= before + 60 && after <= before + 40,
        "{before} MiB held before, {with} with the network there, {after} after"
    );
}

#[test]
#[ignore = "run by the_card_has_its_memory_back_after_a_mask_given_up"]
fn given_back_when_given_up() {
    let Some(ask) = on_card(&NETS[0]) else { return };
    ask(&scene(true), W, H).unwrap();
    drop(ask);
    let holds =
        || memory::told(&GPU.lock().unwrap().as_ref().unwrap().1.adapter).map(|(_, holds)| holds >> 20);
    let Some(before) = holds() else {
        return skipped("this driver does not tell the memory");
    };
    let load = |unwanted: &Arc<AtomicBool>| Subject::load_at(&files(&NETS[2]), |_| Ok(512), unwanted.clone());
    // given up with the network at work: the card has its numbers, and what it had made of the picture
    let unwanted = Arc::new(AtomicBool::new(false));
    let subject = load(&unwanted).unwrap();
    // the first look takes over a second, for the card's programs are made in it; a card that ends sooner is asked again
    // and given up earlier
    let given_up = [300, 100, 30, 0].into_iter().any(|wait| {
        unwanted.store(false, Ordering::Relaxed);
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(wait));
                unwanted.store(true, Ordering::Relaxed);
            });
            subject.mask(&scene(true), W, H).is_err()
        })
    });
    assert!(given_up, "it always ended before it was given up");
    let with = holds().unwrap();
    drop(subject);
    let after = holds().unwrap();
    println!("{before} MiB held before, {with} with the network there, {after} after");
    assert!(
        with >= before + 80 && after <= before + 40,
        "{before} MiB held before, {with} with the network there, {after} after"
    );
}

#[test]
fn an_answer_that_is_not_a_number_is_an_error() {
    if on_card(&NETS[0]).is_none() {
        return;
    }
    let device = gpu().unwrap();
    for wrong in [f64::NAN, f64::INFINITY] {
        let said = ask(
            &device,
            (&scene(true), W, H),
            64,
            ([0.5; 3], [0.5; 3]),
            |picture| Some(picture.slice([0..1, 0..1]) * 0.0 + wrong),
        );
        assert!(
            matches!(said, Err(Error::Gpu(_))),
            "{wrong}: {:?}",
            said.map(|p| p.values[0])
        );
    }
}

/// The scene's subject as the network's own authors' program finds it, in single precision and without a card, in 64
/// places each way: a mask moved by one of its 512 places is an eighth off along its edge.
#[test]
fn the_subject_is_where_it_is_told_to_be() {
    let Some(ask) = on_card(&NETS[2]) else { return };
    let found = ask(&scene(true), W, H).unwrap();
    let told = include_bytes!("subject-of-the-scene.gray");
    for (i, told) in told.iter().enumerate() {
        let part = found
            .values
            .as_chunks::<512>()
            .0
            .iter()
            .skip(i / 64 * 8)
            .take(8)
            .flat_map(|row| &row[i % 64 * 8..][..8])
            .sum::<f32>()
            / 64.0;
        assert!(
            (part - f32::from(*told) / 255.0).abs() < 0.03,
            "at {} across and {} down: {part}, and not {told} of 255",
            i % 64,
            i / 64
        );
    }
}

/// Says that a test, or a part of it, was skipped. Not by `eprintln!`: what that says of a test that passes is not shown.
fn skipped(why: impl std::fmt::Display) {
    let _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("skipped, {why}\n"));
}

/// The network on the card. With no card the test fails, unless the environment says this machine has none
/// on purpose; then it is skipped, and says so.
pub(crate) fn on_card(net: &Net) -> Option<Ask> {
    if !has_files(net) {
        return None;
    }
    // before the time begins to count: the wait for another test is not the card's
    let one = (net.folder == "subject").then(one_subject);
    // what waits for a card that does not answer ends the program, and says in which test
    let until = || revela_render::test_end::deadline(Duration::from_secs(300));
    let _until = until();
    match (net.load)(&files(net)) {
        Ok(ask) => Some(Box::new(move |scene, w, h| {
            let (_one, _until) = (&one, until());
            ask(scene, w, h)
        })),
        Err(e @ Error::NoGpu(_)) => {
            assert!(
                std::env::var_os("REVELA_TESTS_WITHOUT_CARD").is_some(),
                "this test needs a card: {e}"
            );
            skipped(format_args!("this machine has no card: {e}"));
            None
        }
        Err(e) => panic!("the network's files: {e}"),
    }
}

/// A drawn person from the chest up, 1200 wide and 1500 high: the colour at a point, none around them.
fn person(x: f32, y: f32) -> Option<[u8; 3]> {
    let round = |cx: f32, cy: f32, rx: f32, ry: f32| ((x - cx) / rx).powi(2) + ((y - cy) / ry).powi(2) < 1.0;
    let eye = |rx, ry| round(510.0, 580.0, rx, ry) || round(690.0, 580.0, rx, ry);
    Some(match () {
        () if eye(18.0, 18.0) => [50, 35, 25],
        () if eye(38.0, 20.0) => [250, 250, 250],
        () if round(600.0, 780.0, 70.0, 20.0) => [180, 80, 80],
        () if y < 560.0 && round(600.0, 560.0, 240.0, 300.0) => [60, 40, 30],
        () if round(600.0, 600.0, 220.0, 300.0) => [222, 178, 148],
        () if (x - 600.0).abs() < 80.0 && (800.0..1050.0).contains(&y) => [205, 160, 130],
        () if round(600.0, 1500.0, 400.0, 500.0) => [40, 60, 110],
        () => return None,
    })
}

/// A drawn landscape, a clear sky, paler near the horizon, over a dark field with rows of furrows; and a
/// person at the left of it.
fn scene(somebody: bool) -> Vec<u8> {
    (0..H * W)
        .flat_map(|i| {
            let (x, y) = ((i % W) as f32, (i / W) as f32);
            if let Some([r, g, b]) =
                person((x - 0.25 * W as f32) * 3.6 + 600.0, y * 3.6 + 60.0).filter(|_| somebody)
            {
                return [r, g, b, 255];
            }
            let horizon = 230.0 + 12.0 * (x / 60.0).sin();
            if y < horizon {
                let t = y / horizon;
                [
                    (70.0 + 120.0 * t) as u8,
                    (130.0 + 85.0 * t) as u8,
                    (215.0 + 25.0 * t) as u8,
                    255,
                ]
            } else {
                let furrow = 14.0 * (y * y / 260.0 + x / 9.0).sin();
                [
                    (74.0 + furrow) as u8,
                    (88.0 + furrow) as u8,
                    (42.0 + furrow / 2.0) as u8,
                    255,
                ]
            }
        })
        .collect()
}

/// The mean of the plane in a part of the picture.
fn mean(p: &Plane, [left, top, right, bottom]: [f32; 4]) -> f32 {
    let at = |v: f32, n: usize| (v * n as f32) as usize;
    let rows = p
        .values
        .chunks_exact(p.width)
        .take(at(bottom, p.height))
        .skip(at(top, p.height));
    let part: Vec<f32> = rows
        .flat_map(|row| row[at(left, p.width)..at(right, p.width)].iter().copied())
        .collect();
    part.iter().sum::<f32>() / part.len() as f32
}

#[test]
fn each_network_finds_its_own_in_a_drawn_scene_the_same_every_time() {
    for net in &NETS {
        let Some(ask) = on_card(net) else { continue };
        let first = ask(&scene(true), W, H).unwrap();
        assert_eq!(
            (first.width, first.height, first.values.len()),
            (net.side, net.side, net.side * net.side)
        );
        assert!(first.values.iter().all(|v| (0.0..=1.0).contains(v)));
        let (inside, outside) = (mean(&first, net.inside), mean(&first, net.outside));
        assert!(
            inside > 0.9 && outside < 0.1,
            "{}: {inside} inside, {outside} outside",
            net.folder
        );
        assert!(
            ask(&scene(true), W, H).unwrap() == first,
            "the same picture gave another plane"
        );
        let photo = first.resized(W, H);
        assert_eq!((photo.width, photo.height, photo.values.len()), (W, H, W * H));
        assert!(photo.values.iter().all(|v| (0.0..=1.0).contains(v)));
    }
}

#[test]
fn nobody_is_found_in_a_drawn_scene_with_nobody() {
    let Some(ask) = on_card(&NETS[1]) else { return };
    let found = ask(&scene(false), W, H).unwrap();
    assert!(
        found.values.iter().filter(|v| **v > 0.5).count() == 0,
        "{}",
        mean(&found, [0.0, 0.0, 1.0, 1.0])
    );
}

#[test]
fn a_soft_edge_the_network_told_stays_as_soft() {
    // hair thinning out over a wall: the colour and the weight fall together, from full at a third to none at two,
    // in squares of light and shade that say nothing of it: a window as wide as the sky's doubles the error
    let (w, h) = (1500, 900);
    let weight = |x: f32| (2.0 - 3.0 * x).clamp(0.0, 1.0).powi(2);
    let picture: Vec<u8> = (0..w * h)
        .flat_map(|i| {
            let v = weight((i % w) as f32 / w as f32) * 0.8
                + if (i % w / 6 + i / w / 6) % 2 == 0 {
                    0.2
                } else {
                    0.0
                };
            [
                (200.0 - 150.0 * v) as u8,
                (190.0 - 150.0 * v) as u8,
                (170.0 - 140.0 * v) as u8,
                255,
            ]
        })
        .collect();
    let answer = Plane {
        width: 512,
        height: 512,
        values: (0..512 * 512).map(|i| weight((i % 512) as f32 / 512.0)).collect(),
    };
    let wrong = |edge| {
        let out = answer.on_photo(edge, &picture, w, h).unwrap();
        out.iter()
            .enumerate()
            .map(|(i, v)| (f32::from(*v) / 255.0 - weight((i % w) as f32 / w as f32)).abs())
            .sum::<f32>()
            / out.len() as f32
    };
    let (hair, branches) = (wrong(Edge::Hair), wrong(Edge::Branches));
    assert!(
        hair < 0.001 && branches > 0.03,
        "{hair} as hair, {branches} as branches"
    );
}

#[test]
fn a_photo_and_a_mask_do_not_disturb_each_other() {
    for net in &NETS {
        let Some(ask) = on_card(net) else { continue };
        let renderer = revela_render::Renderer::new().unwrap();
        // Linear 0.2 is 124 in sRGB.
        let photo = renderer.upload(60, 40, 1, &[0.2; 60 * 40 * 3]);
        let develop = || renderer.develop(&photo, &Default::default(), 60, 40).unwrap();
        let before = develop();
        assert!(
            before.as_chunks::<4>().0.iter().all(|p| p[0].abs_diff(124) <= 3),
            "{:?}",
            &before[..4]
        );
        let mask = ask(&scene(true), W, H).unwrap();
        assert!(mean(&mask, net.inside) > 0.9 && mean(&mask, net.outside) < 0.1);
        assert!(develop() == before, "the photo came out different after a mask");
        assert!(
            ask(&scene(true), W, H).unwrap() == mask,
            "the mask came out different after a photo"
        );
    }
}

#[test]
fn what_is_not_found_again_in_the_mirrored_picture_is_nothing() {
    // a picture of four by two, bright at the left; one network that sees what is bright, one that says the left of any
    let picture: Vec<u8> = (0..8)
        .flat_map(|i| if i % 4 == 0 { [255; 4] } else { [0; 4] })
        .collect();
    let plane = |values: Vec<f32>| Plane {
        width: 4,
        height: 2,
        values,
    };
    let bright = |rgba: &[u8]| {
        Ok(plane(
            rgba.as_chunks::<4>()
                .0
                .iter()
                .map(|p| f32::from(p[0]) / 255.0)
                .collect(),
        ))
    };
    let left = |_: &[u8]| {
        Ok(plane(
            (0..8).map(|i| if i % 4 == 0 { 1.0 } else { 0.0 }).collect(),
        ))
    };
    assert_eq!(
        crate::twice((&picture, 4), bright).unwrap(),
        bright(&picture).unwrap()
    );
    assert_eq!(crate::twice((&picture, 4), left).unwrap(), plane(vec![0.0; 8]));
}

#[test]
fn the_subject_is_found_at_every_size_the_card_has_room_for() {
    if on_card(&NETS[2]).is_none() {
        return;
    }
    // against a wall: larger, the drawn landscape too is taken for something
    let portrait: Vec<u8> = (0..600 * 600)
        .flat_map(|i| {
            person((i % 600) as f32 * 2.5 - 150.0, (i / 600) as f32 * 2.5).unwrap_or([200, 196, 188])
        })
        .collect::<Vec<_>>()
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|[r, g, b]| [*r, *g, *b, 255])
        .collect();
    for (least, side) in subject::SIDES {
        if free_memory().is_some_and(|free| free < least) {
            skipped(format_args!(
                "the Subject mask at {side}: the card has too little memory free"
            ));
            continue;
        }
        let _one = one_subject();
        let found = subject_of(&files(&NETS[2]), side).unwrap()(&portrait, 600, 600).unwrap();
        assert_eq!((found.width, found.height), (side, side));
        let (inside, outside) = (
            mean(&found, [0.4, 0.2, 0.6, 0.95]),
            mean(&found, [0.0, 0.0, 0.2, 0.6]).max(mean(&found, [0.8, 0.0, 1.0, 0.6])),
        );
        assert!(
            inside > 0.9 && outside < 0.1,
            "at {side}: {inside} inside, {outside} outside"
        );
    }
}

/// A table of the network with its two sizes changed places would be read out of its bounds on the card. The last bytes
/// are chosen so that a sum made to tell damage alone (FNV-1a, 64 bits) comes out as the true file's.
#[test]
fn a_file_forged_on_purpose_never_reaches_the_card() {
    if on_card(&NETS[2]).is_none() {
        return;
    }
    let sum = |bytes: &[u8]| {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
        })
    };
    let mut bytes = std::fs::read(files(&NETS[2]).join("subject.bin")).unwrap();
    let true_sum = sum(&bytes);
    let (table, forged) = (
        b"bb.layers.0.downsample.reduction.weight half 192 384\n",
        b"bb.layers.0.downsample.reduction.weight half 384 192\n",
    );
    let at = bytes.windows(table.len()).position(|w| w == table).unwrap();
    bytes[at..][..table.len()].copy_from_slice(forged);
    *bytes.last_chunk_mut().unwrap() = [27u8, 61, 86, 13, 206, 193, 1, 58, 50, 203, 70, 3, 62, 33, 53, 20];
    assert_eq!((bytes.len() as u64, sum(&bytes)), (subject::FILE_SIZE, true_sum));
    let folder = tempfile::tempdir().unwrap();
    std::fs::write(folder.path().join("subject.bin"), bytes).unwrap();
    let said = subject_of(folder.path(), 512).err();
    assert!(
        matches!(&said, Some(Error::File(path, _)) if path.ends_with("subject.bin")),
        "{said:?}"
    );
}

#[test]
fn a_subject_no_longer_wanted_is_not_looked_for_to_the_end() {
    if on_card(&NETS[2]).is_none() {
        return;
    }
    let _one = one_subject();
    let unwanted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let subject = Subject::load_at(&files(&NETS[2]), |_| Ok(512), unwanted.clone()).unwrap();
    let ask = || subject.mask(&scene(true), W, H);
    let first = ask().unwrap();
    unwanted.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(matches!(ask(), Err(Error::Gpu(_))));
    // the card is as it was
    unwanted.store(false, std::sync::atomic::Ordering::Relaxed);
    assert!(ask().unwrap() == first);
}

/// Its file is large: whoever gives up while it is read, or while its numbers go to the card, does not wait for the rest.
#[test]
fn a_subject_no_longer_wanted_is_not_loaded_to_the_end() {
    if on_card(&NETS[2]).is_none() {
        return;
    }
    let _one = one_subject();
    let load = || {
        let began = Instant::now();
        drop(Subject::load_at(&files(&NETS[2]), |_| Ok(512), Default::default()).unwrap());
        began.elapsed()
    };
    // the time of a whole one, and how long this one went on after it was given up, `part` of the way in; none when it had
    // ended by then. The whole one is timed each time, for a machine is not always as busy
    let stops_after = |part: f32| {
        let whole = load();
        let unwanted = Arc::new(AtomicBool::new(false));
        let given_up = Mutex::new(None);
        let give_up = || {
            unwanted.store(true, Ordering::Relaxed);
            *given_up.lock().unwrap() = Some(Instant::now());
        };
        let (said, ended) = std::thread::scope(|s| {
            let said = Subject::load_at(
                &files(&NETS[2]),
                |_| {
                    if part == 0.0 {
                        give_up();
                    } else {
                        s.spawn(|| {
                            std::thread::sleep(whole.mul_f32(part));
                            give_up();
                        });
                    }
                    Ok(512)
                },
                unwanted.clone(),
            );
            (said, Instant::now())
        });
        let waited = ended.checked_duration_since(given_up.into_inner().unwrap().unwrap());
        println!("given up at {part} of {whole:?}: it stopped after {waited:?}");
        assert!(
            waited.is_none() || matches!(said, Err(Error::Gpu(_))),
            "given up at {part} of the way, it was loaded to the end"
        );
        waited.map(|waited| (whole, waited))
    };
    for part in [0.0, 0.25, 0.5] {
        // to the end there is half of it left at least. A busy machine can hold back one try, or end before it is given
        // up, so one in time of three is enough: a load that does not stop is late in all
        assert!(
            (0..3).any(|_| stops_after(part).is_some_and(|(whole, waited)| waited < whole / 4)),
            "given up at {part} of the way, it went on"
        );
    }
}

/// No card is needed to know a wrong file.
#[test]
fn a_file_with_another_sum_is_refused_with_no_card() {
    let folder = tempfile::tempdir().unwrap();
    // read in more than one piece
    let right = b"the numbers of a network".repeat(300_000);
    assert!(right.len() as u64 > PIECE);
    let sum = format!("{:x}", Sha256::digest(&right));
    let read = |bytes: &[u8], most: u64| {
        std::fs::write(folder.path().join("net.bin"), bytes).unwrap();
        file(folder.path(), "net.bin", &sum, most, &AtomicBool::new(false))
    };
    let most = right.len() as u64;
    assert!(read(&right, most).unwrap() == right);
    let mut changed = right.clone();
    *changed.last_mut().unwrap() ^= 1;
    for (what, bytes, most) in [
        ("changed", &changed[..], most),
        ("cut", &right[1..], most),
        ("empty", &[], most),
        ("too large", &right, most - 1),
    ] {
        assert!(
            matches!(read(bytes, most), Err(Error::File(path, _)) if path.ends_with("net.bin")),
            "{what}"
        );
    }
}

#[test]
fn the_subject_leaves_the_others_as_they_were() {
    let (sky, person, subject) = (on_card(&NETS[0]), on_card(&NETS[1]), on_card(&NETS[2]));
    let (Some(sky), Some(person), Some(subject)) = (sky, person, subject) else {
        return;
    };
    let look = || [&sky, &person].map(|ask| ask(&scene(true), W, H).unwrap());
    let before = look();
    subject(&scene(true), W, H).unwrap();
    drop(subject);
    assert!(look() == before);
}

#[test]
fn the_memory_free_on_the_card_is_what_can_be() {
    if on_card(&NETS[0]).is_none() {
        return;
    }
    let told = memory::told(&GPU.lock().unwrap().as_ref().expect("no card kept").1.adapter);
    let Some((may_hold, holds)) = told else {
        return skipped("this driver does not tell the memory");
    };
    // on a full card a program may hold more than it is told it may
    assert!(
        holds > 0 && may_hold > 0 && holds.max(may_hold) < 1 << 40,
        "{holds} of {may_hold}"
    );
    assert!(
        free_memory().unwrap()
            <= may_hold.max(
                memory::told(&GPU.lock().unwrap().as_ref().unwrap().1.adapter)
                    .unwrap()
                    .0
            )
    );
}

#[test]
fn a_picture_that_is_not_its_size_is_refused() {
    for net in &NETS {
        let Some(ask) = on_card(net) else { continue };
        for (len, w, h) in [(0, 0, 0), (40, 3, 3), (36, 0, 9), (4, usize::MAX, 2)] {
            assert!(
                matches!(ask(&vec![0; len], w, h), Err(Error::Picture)),
                "{len} bytes as {w} x {h}"
            );
        }
    }
}

#[test]
fn a_missing_a_short_and_a_foreign_file_are_errors() {
    let folder = std::env::temp_dir().join(format!("revela-mascaras-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    for (net, name) in NETS
        .iter()
        .filter(|net| has_files(net))
        .flat_map(|net| net.files.iter().map(move |name| (net, *name)))
    {
        let whole = |name: &str| std::fs::read(files(net).join(name)).unwrap();
        let refused = |what: &str| match (net.load)(&folder) {
            Err(Error::File(path, _)) => assert_eq!(path, folder.join(name), "{what}"),
            Err(e) => panic!("{what} {name}: {e}"),
            Ok(_) => panic!("{what} {name} was taken"),
        };
        for name in net.files {
            std::fs::write(folder.join(name), whole(name)).unwrap();
        }
        std::fs::remove_file(folder.join(name)).unwrap();
        refused("missing");
        std::fs::write(folder.join(name), &whole(name)[..20_000]).unwrap();
        refused("short");
        std::fs::write(folder.join(name), "[Desktop Entry]\nType=Application\n").unwrap();
        refused("foreign");
        // larger than any file of a network: refused by its size, before it is read
        std::fs::File::create(folder.join(name))
            .unwrap()
            .set_len(net.most + 1)
            .unwrap();
        let (_, most) = largest_asked_for(|| refused("huge"));
        assert!(most < 1 << 20, "{name}: {most} bytes asked for");
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

/// The top of a tree against the sky: twigs 3 pixels wide and 24 long, every 12, out of a solid crown that is
/// the lower half. Returns the picture and which pixels are sky.
fn branches((w, h): (usize, usize)) -> (Vec<u8>, Vec<bool>) {
    let sky: Vec<bool> = (0..w * h)
        .map(|i| i / w < h / 2 && !(i / w >= h / 2 - 24 && (i % w + i / w / 3) % 12 < 3))
        .collect();
    let picture = sky
        .iter()
        .enumerate()
        .flat_map(|(i, sky)| {
            if *sky {
                [150 + (i / w / 16) as u8, 180, 225, 255]
            } else {
                [60, 45, 35, 255]
            }
        })
        .collect();
    (picture, sky)
}

#[test]
fn the_edge_step_takes_the_sky_in_between_thin_branches_and_leaves_the_branches_out() {
    let (w, h) = (1536, 1024);
    let (picture, sky) = branches((w, h));
    // what the network does with a bare tree: 384 places each way, each blurred with its neighbours, and
    // the sky seen through the branches mostly left out
    let small = (384, 384);
    let mut sums = vec![(0.0f32, 0.0f32); small.0 * small.1];
    for (i, sky) in sky.iter().enumerate() {
        let s = &mut sums[(i / w * small.1 / h) * small.0 + i % w * small.0 / w];
        *s = (s.0 + f32::from(u8::from(*sky)), s.1 + 1.0);
    }
    let at = |x: usize, y: usize| sums[y.min(383) * 384 + x.min(383)];
    let blurred = (0..384usize * 384).map(|i| {
        let near = (0..9usize)
            .map(|k| {
                at(
                    (i % 384 + k % 3).saturating_sub(1),
                    (i / 384 + k / 3).saturating_sub(1),
                )
            })
            .fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
        near.0 / near.1 * if i / 384 >= 384 / 2 - 9 { 0.4 } else { 1.0 }
    });
    let answer = Plane {
        width: small.0,
        height: small.1,
        values: blurred.collect(),
    };
    let wrong = |weights: &[f32]| {
        weights
            .iter()
            .zip(&sky)
            .map(|(w, s)| (w - f32::from(u8::from(*s))).abs())
            .sum::<f32>()
            / sky.len() as f32
    };
    // the mean weight of the sky seen through the branches, and of the branches
    let tree = |weights: &[f32]| {
        let mut sums = [(0.0, 0.0); 2];
        for i in w * (h / 2 - 20)..w * (h / 2 - 4) {
            let s = &mut sums[usize::from(!sky[i])];
            *s = (s.0 + weights[i], s.1 + 1.0);
        }
        (sums[0].0 / sums[0].1, sums[1].0 / sums[1].1)
    };
    let before = answer.resized(w, h).values;
    let after: Vec<f32> = answer
        .on_photo(Edge::Branches, &picture, w, h)
        .unwrap()
        .iter()
        .map(|v| f32::from(*v) / 255.0)
        .collect();
    assert!(
        wrong(&after) < wrong(&before) / 2.0,
        "{} before, {} after",
        wrong(&before),
        wrong(&after)
    );
    let ((sky_before, branch_before), (sky_after, branch_after)) = (tree(&before), tree(&after));
    assert!(
        sky_before < 0.5 && sky_before - branch_before < 0.15,
        "the answer alone does not tell them apart: {sky_before} and {branch_before}"
    );
    assert!(
        sky_after > 0.7 && branch_after < 0.2,
        "{sky_after} and {branch_after}, from {sky_before} and {branch_before}"
    );
}

#[test]
fn the_edge_step_keeps_a_flat_picture_and_takes_any_shape_and_no_wrong_size() {
    // no edge to follow: full stays full and none stays none
    for (edge, value, wanted) in [Edge::Branches, Edge::Hair]
        .into_iter()
        .flat_map(|e| [(e, 1.0, 255), (e, 0.0, 0)])
    {
        let plane = Plane {
            width: 384,
            height: 384,
            values: vec![value; 384 * 384],
        };
        for (w, h) in [(1, 1), (1, 1500), (1500, 1), (383, 385), (1300, 700)] {
            let out = plane.on_photo(edge, &vec![128; w * h * 4], w, h).unwrap();
            assert!(
                out.len() == w * h && out.iter().all(|v| v.abs_diff(wanted) <= 1),
                "{w} x {h}"
            );
        }
        for (len, w, h) in [(0, 0, 0), (40, 3, 3), (4, usize::MAX, 2)] {
            assert!(matches!(
                plane.on_photo(edge, &vec![0; len], w, h),
                Err(Error::Picture)
            ));
        }
    }
}

#[test]
fn a_panic_of_the_card_is_an_error() {
    let error = guarded::<()>(|| panic!("out of {}", "memory")).unwrap_err();
    assert_eq!(error.to_string(), "GPU error: out of memory");
}

#[test]
fn a_card_is_opened_before_the_processor() {
    use DeviceKind::{Cpu, DefaultDevice, DiscreteGpu, IntegratedGpu, VirtualGpu};
    // a machine with these; the default is the first of them, as a library that does not look at the kind has it
    let opened = |there: &[DeviceKind]| {
        card_first(
            |kind| match kind {
                DefaultDevice => there.first().cloned().ok_or("absent"),
                _ => there.iter().find(|k| **k == kind).cloned().ok_or("absent"),
            },
            |e| *e == "absent",
        )
    };
    assert_eq!(opened(&[Cpu, DiscreteGpu(0)]), Ok(DiscreteGpu(0)));
    assert_eq!(opened(&[Cpu, IntegratedGpu(0)]), Ok(IntegratedGpu(0)));
    assert_eq!(opened(&[Cpu, VirtualGpu(0)]), Ok(VirtualGpu(0)));
    assert_eq!(
        opened(&[Cpu, IntegratedGpu(0), DiscreteGpu(0)]),
        Ok(DiscreteGpu(0)),
        "of two cards, the faster kind"
    );
    assert_eq!(opened(&[Cpu]), Ok(Cpu), "with no card, the processor");
    assert_eq!(opened(&[]), Err("absent"));
    let refused = card_first(
        |kind| match kind {
            DiscreteGpu(_) => Err("refused"),
            _ => Ok(Cpu),
        },
        |e| *e == "absent",
    );
    assert_eq!(refused, Err("refused"), "a card that does not open is said");
}
