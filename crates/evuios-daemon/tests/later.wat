;; Asks where the car is at its start and again when a permission was changed, and tells its page once it knows.
(module
  (import "evuios" "send" (func $send (param i32 i32)))
  (memory (export "memory") 2)
  (data (i32.const 0) "{\"id\":\"0\",\"method\":\"vehicle.location.get\",\"params\":{}}")
  (data (i32.const 256) "{\"id\":\"1\",\"method\":\"plugin.send\",\"params\":{\"message\":\"found\"}}")
  (func (export "evuios_alloc") (param i32) (result i32) (i32.const 1024))
  (func $has (param $p i32) (param $len i32) (param $what i32) (result i32)
    (loop $next
      (if (i32.eq (i32.load align=1 (local.get $p)) (local.get $what)) (then (return (i32.const 1))))
      (local.set $p (i32.add (local.get $p) (i32.const 1)))
      (local.set $len (i32.sub (local.get $len) (i32.const 1)))
      (br_if $next (i32.gt_s (local.get $len) (i32.const 3))))
    (i32.const 0))
  (func (export "evuios_handle") (param $p i32) (param $len i32)
    (if (i32.or
          (call $has (local.get $p) (local.get $len) (i32.const 0x72617473)) ;; star
          (call $has (local.get $p) (local.get $len) (i32.const 0x68632e6e))) ;; n.ch
      (then (call $send (i32.const 0) (i32.const 54))))
    (if (call $has (local.get $p) (local.get $len) (i32.const 0x6974616c)) ;; lati
      (then (call $send (i32.const 256) (i32.const 62))))))
