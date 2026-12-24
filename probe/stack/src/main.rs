const SIZE: usize = 2 << 20;

fn left(asks_first: bool) -> usize {
    std::thread::Builder::new()
        .stack_size(SIZE)
        .spawn(move || {
            if asks_first {
                let _ = stacker::remaining_stack();
            }
            stacker::grow(4 << 20, || ());
            stacker::remaining_stack().unwrap_or(0)
        })
        .unwrap()
        .join()
        .unwrap()
}

fn main() {
    for asks_first in [false, true] {
        let found: Vec<usize> = (0..12).map(|_| left(asks_first)).collect();
        let wrong = found.iter().filter(|&&left| left == 0 || left > SIZE).count();
        println!("asks first: {asks_first}, wrong: {wrong} of 12, left: {found:?}");
    }
}
