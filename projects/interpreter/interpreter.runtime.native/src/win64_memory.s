    .text
    .globl memcpy
    .globl memmove
    .globl memset
    .globl memcmp

memcmp:
    xor eax, eax
    test r8, r8
    je .Lcompare_done
.Lcompare_byte:
    movzx eax, byte ptr [rcx]
    movzx r9d, byte ptr [rdx]
    sub eax, r9d
    jne .Lcompare_done
    add rcx, 1
    add rdx, 1
    sub r8, 1
    jne .Lcompare_byte
.Lcompare_done:
    ret

memmove:
    cmp rcx, rdx
    jbe memcpy
    test r8, r8
    je memcpy
    mov rax, rcx
    lea r9, [rcx + r8]
    lea r10, [rdx + r8]
.Lmove_backward:
    sub r9, 1
    sub r10, 1
    mov r11b, [r10]
    mov [r9], r11b
    sub r8, 1
    jne .Lmove_backward
    ret

memcpy:
    mov rax, rcx
    cmp r8, 8
    jb .Lcopy_tail
.Lcopy_word:
    mov r9, [rdx]
    mov [rcx], r9
    add rdx, 8
    add rcx, 8
    sub r8, 8
    cmp r8, 8
    jae .Lcopy_word
.Lcopy_tail:
    test r8, r8
    je .Lcopy_done
.Lcopy_byte:
    mov r9b, [rdx]
    mov [rcx], r9b
    add rdx, 1
    add rcx, 1
    sub r8, 1
    jne .Lcopy_byte
.Lcopy_done:
    ret

memset:
    mov rax, rcx
    movzx edx, dl
    mov r9, 0x0101010101010101
    imul r9, rdx
    cmp r8, 8
    jb .Lfill_tail
.Lfill_word:
    mov [rcx], r9
    add rcx, 8
    sub r8, 8
    cmp r8, 8
    jae .Lfill_word
.Lfill_tail:
    test r8, r8
    je .Lfill_done
.Lfill_byte:
    mov [rcx], dl
    add rcx, 1
    sub r8, 1
    jne .Lfill_byte
.Lfill_done:
    ret
