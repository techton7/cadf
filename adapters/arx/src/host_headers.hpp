// SPDX-License-Identifier: MIT OR Apache-2.0
// Clean-room CADF C++17 ARX/BRX adapter host SDK header guard.

#pragma once

#if defined(CAD_TARGET_BRX) && !defined(_WIN32)
#include "brx_platform_linux.h"
#endif

#if defined(_WIN32)
#ifndef NOMINMAX
#define NOMINMAX
#endif
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#elif !defined(CAD_TARGET_BRX)
using HWND = void*;
#endif

#include "rxregsvc.h"
#include "acdb.h"
#include "dbmain.h"
#include "dbsymtb.h"
#include "dbents.h"
#include "dbpl.h"
#include "dbelipse.h"
#include "dbspline.h"
#include "dbhatch.h"
#include "dblayout.h"
#include "dbxrecrd.h"
#include "dbapserv.h"
#include "dbobjptr.h"
#include "sorttab.h"
#include "AcDbLMgr.h"
#include "acdocman.h"
#include "aced.h"
#include "acedads.h"
#include "acutads.h"
#include "adscodes.h"
#include "geassign.h"
#include "gearc2d.h"
#include "geline2d.h"
#include "gept2dar.h"
#include "gept3dar.h"
#include "gedblar.h"
#include "geintarr.h"
#include "gevptar.h"

#if !defined(CAD_TARGET_BRX)
#include "AcCmColor.h"
#include "dbcolor.h"
#endif
