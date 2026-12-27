; Startcode am Anfang einer Platte mit MBR: sucht die aktive Partition und
; startet ihren ersten Sektor. Das BIOS nennt die Platte in DL.
; Bauen: nasm -f bin -o mbr.bin mbr.asm
org 0x600
bits 16

    cli
    xor ax, ax
    mov ss, ax
    mov sp, 0x7c00
    mov ds, ax
    mov es, ax
    sti
    cld
    ; Platz machen: Der Sektor der Partition gehört an dieselbe Stelle
    mov si, sp
    mov di, 0x600
    mov cx, 256
    rep movsw
    jmp 0:start

start:
    mov si, 0x7be           ; Partitionstabelle
    mov cl, 4
.search:
    test byte [si], 0x80
    jnz .found
    add si, 16
    loop .search
    jmp fail
.found:
    mov eax, [si + 8]       ; erster Sektor
    mov [lba], eax
    mov di, 5               ; Versuche
.read:
    push si
    mov si, packet
    mov ah, 0x42
    int 0x13
    pop si
    jnc .loaded
    xor ah, ah              ; Laufwerk zurücksetzen
    int 0x13
    dec di
    jnz .read
    jmp fail
.loaded:
    cmp word [0x7dfe], 0xaa55
    jne fail
    jmp 0:0x7c00

fail:
    mov si, text
.next:
    lodsb
    test al, al
    jz .end
    mov ah, 0x0e
    mov bx, 7
    int 0x10
    jmp .next
.end:
    int 0x18                ; nächstes Startgerät
    hlt
    jmp .end

align 4
packet:
    dw 16, 1, 0x7c00, 0
lba:
    dd 0, 0
text:
    db "Kein Betriebssystem gefunden", 13, 10, 0

%if $ - $$ > 440
%error "zu lang"
%endif
