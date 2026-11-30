// Bazzulto: system calls go through the vDSO slot (0x1000 + N*8), never a
// local svc. x17 keeps the return address across the slot call; the child
// inherits it but never returns from here.
// __clone(func, stack, flags, arg, ptid, tls, ctid)
//         x0,   x1,    w2,    x3,  x4,   x5,  x6

// syscall(SYS_clone, flags, stack, ptid, tls, ctid)
//         x0,    x1,    x2,   x3,  x4

.global __clone
.hidden __clone
.type   __clone,%function
__clone:
	// align stack and save func,arg
	and x1,x1,#-16
	stp x0,x3,[x1,#-16]!

	// syscall
	uxtw x0,w2
	mov x2,x4
	mov x3,x5
	mov x4,x6
	mov x17,x30
	mov x16,#(0x1000 + 67*8) // vDSO slot SYS_clone
	blr x16

	cbz x0,1f
	// parent
	ret x17
	// child: on the new stack, which holds func,arg
1:	mov x29, 0
	ldp x1,x0,[sp],#16
	blr x1
	mov x16,#0x1000 // vDSO slot SYS_exit
	br x16
