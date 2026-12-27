;; The smallest plugin. Run once per start of EvuiOS to see whether this kernel accepts the lock-down.
(module
  (import "evuios" "send" (func $send (param i32 i32)))
  (memory (export "memory") 2)
  (data (i32.const 0) "{\"id\":\"1\"}")
  (func (export "evuios_alloc") (param i32) (result i32)
    (drop (memory.grow (i32.const 64)))
    (i32.const 65536))
  (func (export "evuios_handle") (param i32 i32) (call $send (i32.const 0) (i32.const 10))))
