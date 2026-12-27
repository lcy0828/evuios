;; Connects at its start, answers "go!!" with three messages, and tells its page when it is over.
(module
  (import "evuios" "send" (func $send (param i32 i32)))
  (memory (export "memory") 2)
  (data (i32.const 0) "{\"id\":\"0\",\"method\":\"devices.connect\",\"params\":{\"socket\":\"a\",\"id\":\"lamp\",\"path\":\"/plugin\"}}")
  (data (i32.const 256) "{\"id\":\"1\",\"method\":\"socket.send\",\"params\":{\"socket\":\"a\",\"text\":\"1\"}}")
  (data (i32.const 512) "{\"id\":\"2\",\"method\":\"plugin.send\",\"params\":{\"message\":\"over\"}}")
  (func (export "evuios_alloc") (param i32) (result i32) (i32.const 1024))
  (func $has (param $p i32) (param $len i32) (param $what i32) (result i32)
    (loop $next
      (if (i32.eq (i32.load align=1 (local.get $p)) (local.get $what)) (then (return (i32.const 1))))
      (local.set $p (i32.add (local.get $p) (i32.const 1)))
      (local.set $len (i32.sub (local.get $len) (i32.const 1)))
      (br_if $next (i32.gt_s (local.get $len) (i32.const 3))))
    (i32.const 0))
  (func (export "evuios_handle") (param $p i32) (param $len i32)
    (if (call $has (local.get $p) (local.get $len) (i32.const 0x72617473)) ;; star
      (then (call $send (i32.const 0) (i32.const 90))))
    (if (call $has (local.get $p) (local.get $len) (i32.const 0x21216f67)) ;; go!!
      (then
        (call $send (i32.const 256) (i32.const 68))
        (i32.store8 (i32.const 320) (i32.const 0x32))
        (call $send (i32.const 256) (i32.const 68))
        (i32.store8 (i32.const 320) (i32.const 0x33))
        (call $send (i32.const 256) (i32.const 68))))
    (if (call $has (local.get $p) (local.get $len) (i32.const 0x736f6c63)) ;; clos
      (then (call $send (i32.const 512) (i32.const 61))))))
