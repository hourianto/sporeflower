# API catalog provenance

The catalogs use SDKs, API documentation, emulator sources and shipped software.
The initial extraction used the toolkit from the
[legacy branch](https://github.com/hourianto/sporeflower/tree/legacy).
See [API declarations](README.md) for the format and use.

* **[MicroEmulator 2.0.4](https://github.com/barteo/microemu/tree/microemulator_2_0_4):**
  CLDC 1.0/1.1, MIDP 2.0, JSR 75/82/120/135, Nokia UI and Siemens declarations
  from the corresponding `org.microemu` Maven artifacts.
* **[KEmulator 2.21.4](https://github.com/shinovon/KEmulator/releases/tag/v2.21.4):**
  `mascotv3-2.21.4`, `jsr256-sensor`, `jsr211-sdk`, `jsr177-crypto`,
  `pigler-api`, `nokiaui-sdk` and `samsung-api`, from its UEI API JARs.
* **[Archived Samsung and Nokia Javadoc](https://github.com/nikita36078/J2ME_Docs/tree/fbfdfed7009369b6bf7a5cce39b8a13f178c2c69/docs):**
  `samsung-audioclip` from Samsung API 1.0 (July 2003);
  `nokia-services-api` from `nokiaapi2`;
  `nokia-payment-api` from Nokia In-App Purchase API 1.0.
* **[Nokia S40 SDK](https://github.com/0x726564/S40-SDK-Classes/tree/decec09b9479214ce790ed3ad2e9e07ef084bdc6):**
  `nokia-s40-internal-api` from `S40v6/jar/cldc11.jar`.
* **[Siemens extensions in KEmulator](https://github.com/shinovon/KEmulator/tree/4dfdfe31243c9bdbcffa987101e27421618e79e8/src/oem/com/siemens/mp):**
  `siemens-extended-api` adds File and VolumeControl declarations.
* **KEmulator source declarations:** `kemulator-extensions` contains
  [TextEditorUtils](https://github.com/shinovon/KEmulator/blob/4dfdfe31243c9bdbcffa987101e27421618e79e8/src/nokia/com/nokia/mid/ui/s40/TextEditorUtils.java),
  [Samsung LCDLight](https://github.com/shinovon/KEmulator/blob/4dfdfe31243c9bdbcffa987101e27421618e79e8/src/oem/com/samsung/util/LCDLight.java),
  [Sprint Location](https://github.com/shinovon/KEmulator/blob/4dfdfe31243c9bdbcffa987101e27421618e79e8/src/oem/com/sprintpcs/util/Location.java) and
  [MMPP BackLight](https://github.com/shinovon/KEmulator/blob/4dfdfe31243c9bdbcffa987101e27421618e79e8/src/oem/mmpp/media/BackLight.java).
* **Earlier SDK imports:** `blackberry-api-7.1.0`, `jsr179-location`, `jsr180-sip`,
  `jsr184`, `jsr211-chapi`, `jsr226-svg`, `jsr229-payment`, `jsr234-amms`,
  `jsr238-global`, `jsr75-pim`, `motorola-api`, `motorola-io-file`,
  `siemens-extra-api`, `siemens-jsr75-file` and `vodafone-api` came from the
  correspondingly named API JARs. Their original download locations were not recorded.

Additional SDK sources include the [J2ME Polish import JARs](https://github.com/Enough-Software/j2mepolish/tree/df1459e1f58a9b8b9d5036117696057da0655335/enough-polish-build/import) for Sprint, LG, Samsung, Siemens, Motorola, Vodafone and JSR 257, and the OEM classes (including NEC) from [KEmulator 2.22.1](https://github.com/shinovon/KEmulator/releases/tag/v2.22.1).

* Motorola [SDK 4.1 and 5.2.1](https://archive.org/details/sdk41ga), [MOTODEV Java ME SDK 3.0](https://firmware.center/projects/EXL/Temp/MotoSE_UIQ3_J2ME/motorola-sdk-studio-j2me.tar), [i830 SDK](https://archive.org/details/i830_j2me-midp2_sdk_distribution_package) and [iDEN Micro3D Javadoc](https://nikita36078.github.io/J2ME_Docs/docs/Motorola_iDEN_API/com/motorola/iden/micro3d/package-summary.html).
* [Sony Ericsson Java ME SDK 2.5.0.6](https://archive.org/details/semc_java_me_cldc_sdk.2-5-0-6), [Samsung Java SDK 1.2.2](https://archive.org/details/samsung-sdk-1.2.2_202205) and [Siemens S75 toolkit](https://siepatch.dev/en/docs/soft/emulators/s75/).
* Nokia [6230 Concept SDK](https://archive.org/download/nokia_sdks_n_dev_tools/n6230_jme_concept_sdk_b0_2.exe), [Asha SDK 1.2](https://archive.org/details/nokia-asha-sdk-1-2-installer-offline-em) and [archived vendor Javadoc](https://github.com/nikita36078/J2ME_Docs/tree/fbfdfed7009369b6bf7a5cce39b8a13f178c2c69/docs) for Nokia, Siemens, KDDI and DoJa.
* [SoftBank MEXA SDK](https://archive.org/details/sdk-mexa), [KDDI ezplus SDK](https://archive.org/details/ezplus_emulator), [phoneME pipe protocol](https://github.com/nikita36078/phoneME-android/tree/fb74df11de23c9e4a34fb46037c6a62e12335258/midp/src/protocol/pipe/classes/com/sun/midp/io/pipe) and [WabaSoft library](https://github.com/saweyer/waba/blob/c7316e76d442ae18309085e50fa1b28c9d3d97d3/source/WabaSources/aux/LibrarySource/lib_waba_ntk/waba/sys/Convert.java).
* [XCE n.TOP 1.0.1f](https://web.archive.org/web/20011118094732id_/http://developer.xce.co.kr/download/setup101f.exe) for SK-VM.

TELUS and Disney declarations come from SDK stubs bundled inside applications. The Vserv JSON parser uses shipped classfiles and the [JSON ME source](https://github.com/suitmedia/org.json.me/tree/c2d966bc6f9c05c081cb667ace9293778ad4e81d/src/main/java/org/json/me).

Opera Mini Mod calls both `FileConnection.setWriteable(boolean)` and
`openOutputStream(long)` on Motorola's file interface. The compile-only
`motorola-handset-clients` extension adds the observed overload to
`motorola-file-boolean`. The client does not establish a throws clause.
