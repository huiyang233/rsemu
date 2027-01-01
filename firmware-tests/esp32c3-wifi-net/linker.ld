/* ESP32-C3 Wi-Fi networking firmware linker script.
 * Places code/rodata in IRAM (0x4038_0000) and data/bss in DRAM (0x3FC8_0000).
 * Both PT_LOAD segments keep VMA == LMA so FirmwareLoader loads ELF32 segments directly.
 *
 * Reserved DRAM tail:
 *   0x3FCD_F000: RESULT_ADDR (u32 status mailbox)
 *   0x3FCD_F800: HOST_PORT_MAILBOX (u32 target host HTTP port)
 *   0x3FCD_FF00: initial stack pointer (grows downward)
 */
ENTRY(_start)

MEMORY
{
    IRAM (rwx) : ORIGIN = 0x40380000, LENGTH = 0x00060000
    DRAM (rw)  : ORIGIN = 0x3FC80000, LENGTH = 0x00060000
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

    /* Keep static data/bss well below mailbox (0x3FCD_F000 / 0x3FCD_F800) and stack (0x3FCD_FF00). */
    . = ASSERT(__bss_end <= 0x3FCD8000, "BSS overlaps mailbox/stack");

    /DISCARD/ :
    {
        *(.eh_frame)
        *(.riscv.attributes)
        *(.comment)
    }
}
