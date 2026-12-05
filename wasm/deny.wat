;; Reject every request with HTTP 403.
(module
  (import "pulsegw" "reject" (func $reject (param i32)))
  (memory (export "memory") 1)
  (func (export "on_request") (result i32)
    (call $reject (i32.const 403))
    (i32.const 1)
  )
)
