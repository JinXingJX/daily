(component
  (core module $plugin
    (memory (export "memory") 1)
    (global $heap (mut i32) (i32.const 4096))
    (data (i32.const 128) "{\22title\22:\22Native extension example\22,\22elements\22:[{\22kind\22:\22text\22,\22text\22:\22This workspace extension is rendered by Daily.\22},{\22kind\22:\22button\22,\22id\22:\22refresh\22,\22label\22:\22Refresh\22}]}")
    (func (export "realloc") (param i32 i32 i32 i32) (result i32)
      (local $next i32)
      global.get $heap
      local.tee $next
      local.get 3
      i32.add
      global.set $heap
      local.get $next
    )
    (func (export "dispatch") (param i32 i32) (result i32)
      (i32.store (i32.const 0) (i32.const 0))
      (i32.store (i32.const 4) (i32.const 128))
      (i32.store (i32.const 8) (i32.const 172))
      (i32.const 0)
    )
  )
  (core instance $plugin-instance (instantiate $plugin))
  (alias core export $plugin-instance "memory" (core memory $memory))
  (alias core export $plugin-instance "realloc" (core func $realloc))
  (alias core export $plugin-instance "dispatch" (core func $dispatch))
  (func (export "dispatch") (param "event-json" string) (result (result string (error string)))
    (canon lift (core func $dispatch) (memory $memory) (realloc $realloc))
  )
)
