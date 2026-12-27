;; Answers {"n":5} from its page with the same message.
(module
  (import "evuios" "send" (func $send (param i32 i32)))
  (memory (export "memory") 2)
  (data (i32.const 16) "{\"id\":\"1\",\"method\":\"plugin.send\",\"params\":{\"message\":{\"n\":0}}}")
  (func (export "evuios_alloc") (param i32) (result i32) (i32.const 1024))
  (func (export "evuios_handle") (param $p i32) (param $len i32)
    (local $i i32)
    (block $done
      (loop $next
        (br_if $done (i32.ge_u (i32.add (local.get $i) (i32.const 5)) (local.get $len)))
        (if (i32.eq (i32.load align=1 (i32.add (local.get $p) (local.get $i))) (i32.const 0x3a226e22))
          (then
            (i32.store8 (i32.const 74) (i32.load8_u (i32.add (i32.add (local.get $p) (local.get $i)) (i32.const 4))))
            (call $send (i32.const 16) (i32.const 62))
            (return)))
        (local.set $i (i32.add (local.get $i) (i32.const 1)))
        (br $next)))))
