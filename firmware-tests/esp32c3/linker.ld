/* ESP32-C3 bare-metal verification firmware linker script.
 * Places code/rodata in IRAM (0x4038_0000) and data/bss/stack in DRAM (0x3FC8_0000).
 * Both PT_LOAD segments keep VMA == LMA so FirmwareLoader loads ELF32 segments directly.
 */
ENTRY(_start)

MEMORY
{
    IRAM (rwx) : ORIGIN = 0x40380000, LENGTH = 0x00040000
    DRAM (rw)  : ORIGIN = 0x3FC80000, LENGTH = 0x00040000
}

SECTIONS
{
    .text : ALIGN(4)
    {
        KEEP(*(.text.entry))
        KEEP(*(.text.trap))
        *(.text .text.*)
    } > IRAM

    .rodata : ALIGN(4)
    {
        *(.rodata .rodata.*)
        *(.srodata .srodata.*)
    } > IRAM

    .data : ALIGN(4)
    {
        __data_start = .;
        *(.data .data.*)
        *(.sdata .sdata.*)
        . = ALIGN(4);
        __data_end = .;
    } > DRAM

    .bss (NOLOAD) : ALIGN(4)
    {
        __bss_start = .;
        *(.bss .bss.*)
        *(.sbss .sbss.*)
        *(COMMON)
        . = ALIGN(4);
        __bss_end = .;
    } > DRAM

    /* Reserved mailbox region at 0x3FC8_F000 for --dump-mem inspection. */
    . = ASSERT(__bss_end <= 0x3FC8E000, "BSS overlaps stack/mailbox");

    __stack_bottom = 0x3FC90000;
    __stack_top    = 0x3FC98000;

    /DISCARD/ :
    {
        *(.eh_frame)
        *(.riscv.attributes)
        *(.comment)
    }
}
