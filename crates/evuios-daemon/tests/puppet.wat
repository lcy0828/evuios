;; Does what its page tells it: a message is a call to make, or one of the words "spin", "work" and "flood".
;; Whatever else it gets it passes on to the page, or how long it is if that is long.
(module
  (import "evuios" "send" (func $send (param i32 i32)))
  (import "evuios" "log" (func $log (param i32 i32 i32)))
  (import "evuios" "now_ms" (func $now (result i64)))
  (memory (export "memory") 2)
  (data (i32.const 0) "{\"id\":\"~\",\"method\":\"plugin.send\",\"params\":{\"message\":")
  (data (i32.const 128) "still at it")
  (data (i32.const 256) "{\"id\":\"f\",\"method\":\"system.info\",\"params\":{}}")
  (func (export "evuios_alloc") (param $len i32) (result i32)
    (local $more i32)
    (local.set $more (i32.sub (i32.add (i32.shr_u (local.get $len) (i32.const 16)) (i32.const 2)) (memory.size)))
    (if (i32.gt_s (local.get $more) (i32.const 0)) (then (drop (memory.grow (local.get $more)))))
    (i32.const 65536))

  (func $work (local $at i32) (local $until i64) (local $next i64)
    (local.set $until (i64.add (call $now) (i64.const 2500)))
    (loop $on
      (if (i64.ge_s (call $now) (local.get $next)) (then
        (call $log (i32.const 1) (i32.const 128) (i32.const 11))
        (local.set $next (i64.add (call $now) (i64.const 300)))))
      (br_if $on (i64.lt_s (call $now) (local.get $until)))))

  ;; The head at 1024, then what follows it.
  (func $tell (param $p i32) (param $len i32) (local $at i32)
    (memory.copy (i32.const 1024) (i32.const 0) (i32.const 53))
    (local.set $at (i32.const 1077))
    (if (i32.lt_u (local.get $len) (i32.const 3000))
      (then
        (memory.copy (local.get $at) (local.get $p) (local.get $len))
        (local.set $at (i32.add (local.get $at) (local.get $len))))
      (else
        (local.set $at (i32.add (local.get $at) (i32.const 9)))
        (loop $digit
          (i32.store8 (local.get $at) (i32.add (i32.const 48) (i32.rem_u (local.get $len) (i32.const 10))))
          (local.set $at (i32.sub (local.get $at) (i32.const 1)))
          (local.set $len (i32.div_u (local.get $len) (i32.const 10)))
          (br_if $digit (local.get $len)))
        ;; Blanks before a number are fine.
        (loop $blank
          (if (i32.ge_u (local.get $at) (i32.const 1077)) (then
            (i32.store8 (local.get $at) (i32.const 32))
            (local.set $at (i32.sub (local.get $at) (i32.const 1)))
            (br $blank))))
        (local.set $at (i32.const 1087))))
    (i32.store16 (local.get $at) (i32.const 0x7d7d))
    (call $send (i32.const 1024) (i32.sub (local.get $at) (i32.const 1022))))

  (func (export "evuios_handle") (param $p i32) (param $len i32)
    ;; {"type":"start"}
    (if (i32.eq (local.get $len) (i32.const 16)) (then (return)))
    ;; {"id":"~ is the answer to what it has passed on.
    (if (i64.eq (i64.load align=1 (local.get $p)) (i64.const 0x7e223a226469227b)) (then (return)))
    ;; {"type":"event","name":"plugin.message","data":{"from":"page","message": and two brackets after it.
    (if (i64.ne (i64.load offset=24 align=1 (local.get $p)) (i64.const 0x6d2e6e6967756c70))
      (then (return (call $tell (local.get $p) (local.get $len)))))
    (local.set $p (i32.add (local.get $p) (i32.const 72)))
    (if (i32.eq (i32.load8_u (local.get $p)) (i32.const 0x7b))
      (then (return (call $send (local.get $p) (i32.sub (local.get $len) (i32.const 74))))))
    (if (i32.eq (i32.load8_u offset=1 (local.get $p)) (i32.const 0x73)) (then (loop $spin (br $spin))))
    (if (i32.eq (i32.load8_u offset=1 (local.get $p)) (i32.const 0x77)) (then (return (call $work))))
    (loop $flood (call $send (i32.const 256) (i32.const 45)) (br $flood))))
