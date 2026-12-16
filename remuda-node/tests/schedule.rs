use remuda::{image::Image, tick::Counters};
use remuda_core::Registry;
use std::path::Path;
use std::sync::Arc;

fn schedule_image() -> Image {
    Image::spawn(
        Path::new("/tmp/remuda-schedule-after.sock"),
        Arc::new(Registry::new()),
        Arc::new(Counters::default()),
    )
}

fn eval(image: &Image, code: &str) {
    image.eval(code, None).expect("schedule Lua assertion");
}

#[test]
fn after_is_seconds_from_creation_and_every_applies_after_the_first_fire() {
    let image = schedule_image();
    eval(&image, "remuda._run_due_schedules(100)");
    eval(
        &image,
        include_str!("fixtures/schedule/after_is_seconds_from_creation_and_every_applies_after_the_first_fire.lua"),
    );
}

#[test]
fn omitted_after_keeps_the_uptime_dependent_first_fire() {
    let image = schedule_image();
    eval(&image, "remuda._run_due_schedules(100)");
    eval(
        &image,
        r#"
        local fires = 0
        local handle = remuda.schedule({ every = 10, run = function() fires = fires + 1 end })
        remuda._run_due_schedules(100)
        assert(fires == 1, "without after, an already-uptime-due schedule fires on the next tick")
        remuda.cancel(handle)
        "#,
    );
}

#[test]
fn after_must_be_a_nonnegative_number() {
    let image = schedule_image();
    eval(
        &image,
        r#"
        for _, after in ipairs({ "5", -1 }) do
          local ok = pcall(remuda.schedule, {
            every = 10, after = after, run = function() end,
          })
          assert(not ok, "invalid after value was accepted")
        end
        "#,
    );
}

#[test]
fn each_due_schedule_gets_a_fresh_instruction_budget() {
    let image = schedule_image();
    eval(
        &image,
        include_str!("fixtures/schedule/each_due_schedule_gets_a_fresh_instruction_budget.lua"),
    );
    image
        .submit_due_schedules(10.0)
        .expect("queue native schedule tick")
        .recv_timeout(std::time::Duration::from_secs(3))
        .expect("native schedule tick completes")
        .expect("schedule preparation succeeds");
    eval(
        &image,
        "assert(total == 20000200000, 'each due callback should complete within its own budget')",
    );
}
