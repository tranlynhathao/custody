//! The two networks that look for plates, on pictures drawn here: no photograph of a vehicle is
//! kept in the repository. How often they miss real plates is measured in `bench/things`.

use custody_video::detect::Image;
use custody_video::plate::PlateDetector;
use custody_video::text::TextDetector;
use custody_video::Rect;

const WHOLE: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 1.0,
    h: 1.0,
};
/// Letters as five rows of three squares.
const LETTERS: [[u8; 5]; 6] = [
    [0b111, 0b100, 0b111, 0b100, 0b111],
    [0b101, 0b101, 0b111, 0b101, 0b101],
    [0b100, 0b100, 0b100, 0b100, 0b111],
    [0b111, 0b010, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
];

/// Grey, with a white plate of black letters in the middle, and where it is in fractions.
fn picture(width: usize, height: usize, plate: bool) -> (Vec<u8>, Rect) {
    const CELL: usize = 14;
    let (wide, tall) = (LETTERS.len() * 4 * CELL + CELL, 7 * CELL);
    let (left, top) = ((width - wide) / 2, (height - tall) / 2);
    let mut data = vec![90u8; width * height * 3];
    let mut fill = |x: usize, y: usize, w: usize, h: usize, value: u8| {
        for row in y..y + h {
            data[(row * width + x) * 3..(row * width + x + w) * 3].fill(value);
        }
    };
    if plate {
        fill(left, top, wide, tall, 240);
        for (n, letter) in LETTERS.iter().enumerate() {
            for (row, bits) in letter.iter().enumerate() {
                for column in 0..3 {
                    if bits & (0b100 >> column) != 0 {
                        let x = left + CELL + (n * 4 + column) * CELL;
                        fill(x, top + CELL + row * CELL, CELL, CELL, 10);
                    }
                }
            }
        }
    }
    let fraction = |v: usize, of: usize| v as f32 / of as f32;
    let rect = Rect {
        x: fraction(left + CELL, width),
        y: fraction(top + CELL, height),
        w: fraction(wide - 2 * CELL, width),
        h: fraction(5 * CELL, height),
    };
    (data, rect)
}

#[test]
fn writing_on_a_plate_is_found_whatever_the_shape_of_the_picture() {
    let writing = TextDetector::new(0.5).unwrap();
    let plates = PlateDetector::new(0.2).unwrap();
    // Wide, square and tall: the three inputs the networks are planned for.
    for (width, height) in [(960, 360), (640, 640), (400, 900)] {
        let (data, letters) = picture(width, height, true);
        let image = Image {
            data: &data,
            width,
            height,
        };
        let found = writing.detect_in(image, WHOLE, 640).unwrap();
        // Every part of the letters is inside one of the boxes reported.
        for step in 0..50 {
            let x = letters.x + letters.w * (step as f32 + 0.5) / 50.0;
            let y = letters.y + letters.h / 2.0;
            assert!(
                found.iter().any(|f| {
                    (f.rect.x..=f.rect.x + f.rect.w).contains(&x)
                        && (f.rect.y..=f.rect.y + f.rect.h).contains(&y)
                }),
                "{width}x{height}: letters at {x:.2},{y:.2} are not covered by {found:?}"
            );
        }
        // Whether the plate network takes this drawing for a plate is not asked; it must run.
        plates.detect_in(image, WHOLE, 640).unwrap();

        let (blank, _) = picture(width, height, false);
        let empty = Image {
            data: &blank,
            width,
            height,
        };
        assert_eq!(writing.detect_in(empty, WHOLE, 640).unwrap(), []);
    }
}
