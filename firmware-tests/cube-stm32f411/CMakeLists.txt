cmake_minimum_required(VERSION 3.20)

# Bare-metal ARM Cortex-M4F toolchain setup (must precede project())
set(CMAKE_SYSTEM_NAME Generic)
set(CMAKE_SYSTEM_PROCESSOR arm)
set(CMAKE_TRY_COMPILE_TARGET_TYPE STATIC_LIBRARY)

# Locate arm-none-eabi-* toolchain
if(NOT DEFINED ARM_TOOLCHAIN_BIN AND DEFINED ENV{ARM_TOOLCHAIN_BIN})
    set(ARM_TOOLCHAIN_BIN "$ENV{ARM_TOOLCHAIN_BIN}")
endif()

if(DEFINED ARM_TOOLCHAIN_BIN AND EXISTS "${ARM_TOOLCHAIN_BIN}/arm-none-eabi-gcc.exe")
    set(TC_PREFIX "${ARM_TOOLCHAIN_BIN}/arm-none-eabi-")
elseif(DEFINED ARM_TOOLCHAIN_BIN AND EXISTS "${ARM_TOOLCHAIN_BIN}/arm-none-eabi-gcc")
    set(TC_PREFIX "${ARM_TOOLCHAIN_BIN}/arm-none-eabi-")
else()
    find_program(ARM_GCC_PATH arm-none-eabi-gcc)
    if(ARM_GCC_PATH)
        get_filename_component(ARM_TOOLCHAIN_BIN "${ARM_GCC_PATH}" DIRECTORY)
        set(TC_PREFIX "${ARM_TOOLCHAIN_BIN}/arm-none-eabi-")
    else()
        file(GLOB_RECURSE _FOUND_GCC "C:/ArmToolchain/*/bin/arm-none-eabi-gcc.exe" "C:/ArmToolchain/bin/arm-none-eabi-gcc.exe")
        if(_FOUND_GCC)
            list(GET _FOUND_GCC 0 _FIRST_GCC)
            get_filename_component(ARM_TOOLCHAIN_BIN "${_FIRST_GCC}" DIRECTORY)
            set(TC_PREFIX "${ARM_TOOLCHAIN_BIN}/arm-none-eabi-")
        else()
            message(FATAL_ERROR "arm-none-eabi-gcc not found. Pass -DARM_TOOLCHAIN_BIN=<path-to-bin>.")
        endif()
    endif()
endif()

if(EXISTS "${ARM_TOOLCHAIN_BIN}/arm-none-eabi-gcc.exe")
    set(TC_EXT ".exe")
else()
    set(TC_EXT "")
endif()

set(CMAKE_C_COMPILER   "${TC_PREFIX}gcc${TC_EXT}")
set(CMAKE_ASM_COMPILER "${TC_PREFIX}gcc${TC_EXT}")
set(CMAKE_OBJCOPY      "${TC_PREFIX}objcopy${TC_EXT}")
set(CMAKE_OBJDUMP      "${TC_PREFIX}objdump${TC_EXT}")
set(CMAKE_SIZE         "${TC_PREFIX}size${TC_EXT}")

project(cube_stm32f411 C ASM)

if(NOT DEFINED STM32CUBE_DIR)
    set(STM32CUBE_DIR "C:/ST/STM32Cube")
endif()

set(HAL_DIR      "${STM32CUBE_DIR}/stm32f4xx_hal_driver")
set(CMSIS_DEV    "${STM32CUBE_DIR}/cmsis_device_f4")
set(CMSIS_CORE   "${STM32CUBE_DIR}/CMSIS_5/CMSIS/Core/Include")
set(FREERTOS_DIR "${STM32CUBE_DIR}/FreeRTOS-Kernel")

set(MCU_FLAGS
    -mcpu=cortex-m4
    -mthumb
    -mfpu=fpv4-sp-d16
    -mfloat-abi=hard
)

set(HAL_SOURCES
    ${HAL_DIR}/Src/stm32f4xx_hal.c
    ${HAL_DIR}/Src/stm32f4xx_hal_cortex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_rcc.c
    ${HAL_DIR}/Src/stm32f4xx_hal_rcc_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_pwr.c
    ${HAL_DIR}/Src/stm32f4xx_hal_pwr_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_flash.c
    ${HAL_DIR}/Src/stm32f4xx_hal_flash_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_gpio.c
    ${HAL_DIR}/Src/stm32f4xx_hal_exti.c
    ${HAL_DIR}/Src/stm32f4xx_hal_dma.c
    ${HAL_DIR}/Src/stm32f4xx_hal_dma_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_uart.c
    ${HAL_DIR}/Src/stm32f4xx_hal_spi.c
    ${HAL_DIR}/Src/stm32f4xx_hal_i2c.c
    ${HAL_DIR}/Src/stm32f4xx_hal_tim.c
    ${HAL_DIR}/Src/stm32f4xx_hal_tim_ex.c
    ${HAL_DIR}/Src/stm32f4xx_hal_adc.c
    ${HAL_DIR}/Src/stm32f4xx_hal_adc_ex.c
)

set(FREERTOS_SOURCES
    ${FREERTOS_DIR}/list.c
    ${FREERTOS_DIR}/queue.c
    ${FREERTOS_DIR}/tasks.c
    ${FREERTOS_DIR}/timers.c
    ${FREERTOS_DIR}/event_groups.c
    ${FREERTOS_DIR}/portable/GCC/ARM_CM4F/port.c
    ${FREERTOS_DIR}/portable/MemMang/heap_4.c
)

set(APP_SOURCES
    Src/startup_stm32f411xe.s
    Src/system_stm32f4xx.c
    Src/stm32f4xx_it.c
    Src/main.c
)

add_executable(${PROJECT_NAME}.elf
    ${APP_SOURCES}
    ${HAL_SOURCES}
    ${FREERTOS_SOURCES}
)

target_include_directories(${PROJECT_NAME}.elf PRIVATE
    Inc
    ${HAL_DIR}/Inc
    ${CMSIS_DEV}/Include
    ${CMSIS_CORE}
    ${FREERTOS_DIR}/include
    ${FREERTOS_DIR}/portable/GCC/ARM_CM4F
)

target_compile_definitions(${PROJECT_NAME}.elf PRIVATE
    STM32F411xE
    USE_HAL_DRIVER
    HSE_VALUE=8000000U
)

target_compile_options(${PROJECT_NAME}.elf PRIVATE
    ${MCU_FLAGS}
    -Og
    -g3
    -Wall
    -ffunction-sections
    -fdata-sections
    $<$<COMPILE_LANGUAGE:C>:-std=gnu11>
    $<$<COMPILE_LANGUAGE:ASM>:-x assembler-with-cpp>
)

target_link_options(${PROJECT_NAME}.elf PRIVATE
    ${MCU_FLAGS}
    -specs=nano.specs
    -specs=nosys.specs
    -T${CMAKE_SOURCE_DIR}/linker.ld
    -Wl,--gc-sections
    -Wl,-Map=${CMAKE_BINARY_DIR}/${PROJECT_NAME}.map
)

target_link_libraries(${PROJECT_NAME}.elf PRIVATE c m nosys)

add_custom_command(TARGET ${PROJECT_NAME}.elf POST_BUILD
    COMMAND ${CMAKE_OBJCOPY} -O binary $<TARGET_FILE:${PROJECT_NAME}.elf> ${CMAKE_BINARY_DIR}/${PROJECT_NAME}.bin
    COMMAND ${CMAKE_SIZE} $<TARGET_FILE:${PROJECT_NAME}.elf>
    COMMENT "Generating ${PROJECT_NAME}.bin and printing section sizes"
)

# Extended bare-HAL peripheral test firmware (no FreeRTOS)
set(EXT_TARGET_NAME ${PROJECT_NAME}_ext)

add_executable(${EXT_TARGET_NAME}.elf
    Src/startup_stm32f411xe.s
    Src/system_stm32f4xx.c
    Src/stm32f4xx_it_ext.c
    Src/main_ext.c
    ${HAL_SOURCES}
)

target_include_directories(${EXT_TARGET_NAME}.elf PRIVATE
    Inc
    ${HAL_DIR}/Inc
    ${CMSIS_DEV}/Include
    ${CMSIS_CORE}
)

target_compile_definitions(${EXT_TARGET_NAME}.elf PRIVATE
    STM32F411xE
    USE_HAL_DRIVER
    HSE_VALUE=8000000U
)

target_compile_options(${EXT_TARGET_NAME}.elf PRIVATE
    ${MCU_FLAGS}
    -Og
    -g3
    -Wall
    -ffunction-sections
    -fdata-sections
    $<$<COMPILE_LANGUAGE:C>:-std=gnu11>
    $<$<COMPILE_LANGUAGE:ASM>:-x assembler-with-cpp>
)

target_link_options(${EXT_TARGET_NAME}.elf PRIVATE
    ${MCU_FLAGS}
    -specs=nano.specs
    -specs=nosys.specs
    -T${CMAKE_SOURCE_DIR}/linker.ld
    -Wl,--gc-sections
    -Wl,-Map=${CMAKE_BINARY_DIR}/${EXT_TARGET_NAME}.map
)

target_link_libraries(${EXT_TARGET_NAME}.elf PRIVATE c m nosys)

add_custom_command(TARGET ${EXT_TARGET_NAME}.elf POST_BUILD
    COMMAND ${CMAKE_OBJCOPY} -O binary $<TARGET_FILE:${EXT_TARGET_NAME}.elf> ${CMAKE_BINARY_DIR}/${EXT_TARGET_NAME}.bin
    COMMAND ${CMAKE_SIZE} $<TARGET_FILE:${EXT_TARGET_NAME}.elf>
    COMMENT "Generating ${EXT_TARGET_NAME}.bin and printing section sizes"
)
